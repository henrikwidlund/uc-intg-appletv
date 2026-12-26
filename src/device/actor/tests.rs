// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Test helpers for the actor, and tests of the parent module.

use super::ctx::tests::ready_rx;
use super::*;
use crate::config_store::{FileStore, SiriMode};
use crate::device::{Command, DeviceAddr, Request, SiriEvent};
use crate::panics::{PanicReport, Part};
use crate::test_support::{WAIT_LIMIT, artwork_store, until, until_async_within};
use ratv::mrp::PlaybackState;
use serde_json::Value;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use tokio::sync::oneshot;
use ucr_integration::voice::VoiceErrorKind;

pub(crate) use super::playing::save_cache_now;

pub(super) const LONG: Duration = Duration::from_secs(3600);

/// A function that a test runs on the actor, see [`DeviceMsg::Run`].
pub(crate) type TestFn = Box<dyn FnOnce(&mut AppleTvActor, &mut Ctx<AppleTvActor>) + Send>;

/// Runs `test` on a [`tokio::task::LocalSet`]: the actors run as local tasks.
pub(crate) async fn local<F: Future>(test: F) -> F::Output {
    tokio::task::LocalSet::new().run_until(test).await
}

/// For any message: the answer `()` comes when the actor has handled it. A reply channel in
/// the message gets its own answer.
impl Request for DeviceMsg {
    type Reply = ();

    fn into_msg(self, reply: oneshot::Sender<()>) -> DeviceMsg {
        Self::Run(Box::new(move |act, ctx| {
            act.dispatch(self, ctx);
            let _ = reply.send(());
        }))
    }
}

#[test]
fn device_span_only_with_debug_logs() {
    use tracing_subscriber::filter::Targets;
    use tracing_subscriber::layer::SubscriberExt;
    // The filter type of the log output of `ucr-integration`.
    let with = |filter: &str| {
        tracing_subscriber::registry().with(filter.parse::<Targets>().expect("filter"))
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

/// A new position: build the attributes of all entities and send them to the link.
#[tokio::test]
async fn alloc_position_emit() {
    local(async {
        let (tx, mut events) = mpsc::unbounded_channel();
        let actor = idle_actor_with("alloc-emit", tx);
        let allocs = actor
            .send(Run(move |act: &mut AppleTvActor| {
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
                    // The link reads each event. So the channel reuses its blocks of 32
                    // events, and the send allocates nothing.
                    while events.try_recv().is_ok() {}
                })
                .1
            }))
            .await
            .expect("send");
        // No allocation for an emit: the change is sent in the event itself. The media player
        // change has no update of the library: the link builds it when it sends the pair. The
        // mean is rounded up, so the one channel block of about 2.6 KB that all runs together
        // add counts as 1 block. Without the reads, the channel adds a block per 32 sends.
        assert!(allocs.blocks <= 1 && allocs.bytes <= 40, "{allocs:?}");
    })
    .await;
}

/// Makes the actor panic, see [`Run`].
fn panic_now(_: &mut AppleTvActor) {
    panic!("test panic of the actor");
}

/// A message that makes the actor panic.
pub(crate) fn panic_msg() -> DeviceMsg {
    DeviceMsg::Run(Box::new(|act, _| panic_now(act)))
}

/// A panic of the actor ends its task and is reported with its key. Its address then sends
/// nothing, and a message that waits for an answer gets an error.
#[tokio::test]
async fn a_panic_of_the_actor_is_reported() {
    local(async {
        let actor = new_actor("panic", no_link());
        let key = actor.key.clone();
        let (tx, mut panics) = mpsc::unbounded_channel();
        let (addr_tx, rx) = mpsc::unbounded_channel();
        let addr = DeviceAddr::new(addr_tx);
        PanicReport::new(key.clone(), tx).spawn_local(Part::Actor, actor.into_task(rx));
        let answer = addr.send(Run(panic_now));
        assert!(answer.await.is_err(), "no answer after the panic");
        let panicked = tokio::time::timeout(WAIT_LIMIT, panics.recv())
            .await
            .expect("a report in time")
            .expect("a report");
        assert!(Arc::ptr_eq(&key, &panicked.key));
        assert_eq!(Part::Actor, panicked.part);
        assert!(!addr.connected(), "the actor has ended");
    })
    .await;
}

/// A channel to the link that drops all device events.
fn no_link() -> mpsc::UnboundedSender<DeviceEvent> {
    mpsc::unbounded_channel().0
}

/// A device event without its data. A status has its `wanted` flag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Seen {
    Status(DeviceStatus, bool),
    Changes,
}

/// The status and change events that are queued, without their data. Changes in a row count
/// once.
pub(super) fn take_seen(events: &mut mpsc::UnboundedReceiver<DeviceEvent>) -> Vec<Seen> {
    let mut seen: Vec<_> = std::iter::from_fn(|| events.try_recv().ok())
        .filter_map(|msg| match msg {
            DeviceEvent::Status { status, wanted, .. } => Some(Seen::Status(status, wanted)),
            DeviceEvent::Change(_) => Some(Seen::Changes),
            // An actor does not send it: only tests send it to a link.
            DeviceEvent::Panic => None,
        })
        .collect();
    seen.dedup_by(|a, b| *a == Seen::Changes && *b == Seen::Changes);
    seen
}

/// Run `end` on an actor that connects, and return the events that it sends. With `connected`,
/// the entities show a connection from before.
async fn events_of_a_connect_end(name: &str, want: bool, connected: bool, end: Step) -> Vec<Seen> {
    let (tx, mut events) = mpsc::unbounded_channel();
    let actor = idle_actor_with(name, tx);
    let connecting = Run(move |act: &mut AppleTvActor| {
        act.want = want;
        act.s.connected = connected;
        act.set_status(DeviceStatus::Connecting);
    });
    actor.send(connecting).await.expect("send");
    take_seen(&mut events);
    actor.send(end).await.expect("send");
    // The reconnect timer of a failed connect must not start a connect in the test.
    actor.send(Step::CancelTimers).await.expect("send");
    take_seen(&mut events)
}

/// The status tells whether the connection is wanted. A disconnect that is asked for after a
/// lost connection sends `Disconnected` again, not wanted.
#[tokio::test]
async fn status_tells_whether_the_connection_is_wanted() {
    local(async {
        use DeviceStatus::{Connected, Disconnected};
        let (tx, mut events) = mpsc::unbounded_channel();
        let actor = idle_actor_with("status-wanted", tx);
        let connected = Run(|act: &mut AppleTvActor| {
            act.want = true;
            act.set_status(Connected);
        });
        actor.send(connected).await.expect("send");
        step(&actor, Step::LostConnection).await;
        actor.send(DeviceMsg::Disconnect).await.expect("send");
        actor.send(DeviceMsg::Disconnect).await.expect("send");
        let statuses: Vec<_> = std::iter::from_fn(|| events.try_recv().ok())
            .filter_map(|msg| match msg {
                DeviceEvent::Status { status, wanted, .. } => Some((status, wanted)),
                DeviceEvent::Change(_) | DeviceEvent::Panic => None,
            })
            .collect();
        assert_eq!(
            vec![
                (Connected, true),
                (Disconnected, true),
                (Disconnected, false)
            ],
            statuses
        );
    })
    .await;
}

/// A pairing error tells the link whether the device rejected the credentials. Another device
/// at the address gives the same status and `wanted`, and `rejected` is `false`, also after a
/// connect that the device rejected.
#[tokio::test]
async fn pairing_error_tells_whether_the_credentials_were_rejected() {
    local(async {
        let (tx, mut events) = mpsc::unbounded_channel();
        let actor = idle_actor_with("pairing-rejected", tx);
        for (name, end, expected) in [
            ("rejected", Step::PairingFailed, true),
            ("other device", Step::OtherDevice, false),
        ] {
            // A new connect starts.
            let connecting = Run(|act: &mut AppleTvActor| {
                act.want = true;
                act.set_status(DeviceStatus::Connecting);
            });
            actor.send(connecting).await.expect("send");
            actor.send(end).await.expect("send");
            let mut statuses: Vec<_> = std::iter::from_fn(|| events.try_recv().ok())
                .filter_map(|msg| match msg {
                    DeviceEvent::Status {
                        status,
                        wanted,
                        rejected,
                    } => Some((status, wanted, rejected)),
                    DeviceEvent::Change(_) | DeviceEvent::Panic => None,
                })
                .collect();
            let last = statuses.pop();
            assert_eq!(
                Some((DeviceStatus::AuthError, true, expected)),
                last,
                "{name}"
            );
            assert_eq!(
                Some(&(DeviceStatus::Connecting, true, false)),
                statuses.first(),
                "{name}"
            );
            // Only `AuthError` can have it.
            assert!(statuses.iter().all(|s| !s.2), "{name}: {statuses:?}");
        }
    })
    .await;
}

/// A failed connect sends the status, then the states. A device that was not connected sends no
/// states.
#[tokio::test]
async fn failed_connect_sends_the_status_and_the_states() {
    local(async {
        use DeviceStatus::{AuthError, Disconnected};
        let failed = Step::ConnectFailed;
        assert_eq!(
            vec![Seen::Status(Disconnected, true)],
            events_of_a_connect_end("connect-end-failed", true, false, failed).await
        );
        let failed = Step::ConnectFailed;
        assert_eq!(
            vec![Seen::Status(Disconnected, true), Seen::Changes],
            events_of_a_connect_end("connect-end-lost", true, true, failed).await
        );
        let pairing = Step::PairingFailed;
        assert_eq!(
            vec![
                Seen::Status(Disconnected, true),
                Seen::Status(AuthError, true)
            ],
            events_of_a_connect_end("connect-end-pairing", true, false, pairing).await
        );
        // Not asked to connect.
        let failed = Step::ConnectFailed;
        assert_eq!(
            vec![Seen::Status(Disconnected, false)],
            events_of_a_connect_end("connect-end-unwanted", false, false, failed).await
        );
        let pairing = Step::PairingFailed;
        assert_eq!(
            vec![
                Seen::Status(Disconnected, false),
                Seen::Status(AuthError, false)
            ],
            events_of_a_connect_end("connect-end-unwanted-pairing", false, false, pairing).await
        );
    })
    .await;
}

/// Keeps the events of one voice session: the error text, or "ready" or "finished".
pub(super) struct SiriEvents {
    rx: mpsc::UnboundedReceiver<SiriEvent>,
    seen: Vec<String>,
    /// The kind of each error.
    errors: Vec<VoiceErrorKind>,
}

impl SiriEvents {
    /// The events of the returned sender.
    pub(super) fn new() -> (Self, mpsc::UnboundedSender<SiriEvent>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let (seen, errors) = (Vec::new(), Vec::new());
        (Self { rx, seen, errors }, tx)
    }

    /// Returns the events so far.
    pub(super) fn all(&mut self) -> Vec<String> {
        while let Ok(event) = self.rx.try_recv() {
            let text = match event {
                SiriEvent::Ready(_) => "ready".into(),
                SiriEvent::End(Ok(())) => "finished".into(),
                SiriEvent::End(Err(e)) => {
                    self.errors.push(e.kind());
                    e.message().to_owned()
                }
            };
            self.seen.push(text);
        }
        self.seen.clone()
    }

    /// Returns the kinds of the errors so far.
    pub(super) fn errors(&mut self) -> Vec<VoiceErrorKind> {
        self.all();
        self.errors.clone()
    }
}

/// An actor that is not connected. It does not connect until it gets `Connect`.
pub(super) fn idle_actor(name: &str) -> DeviceAddr {
    idle_actor_with(name, no_link())
}

/// An [`idle_actor`] that shows a connect, without a connect that runs: a command waits for it,
/// up to [`CONNECT_WAIT`](super::CONNECT_WAIT).
pub(crate) async fn connecting_actor(name: &str) -> DeviceAddr {
    let actor = idle_actor(name);
    let connecting = Run(|act: &mut AppleTvActor| {
        act.want = true;
        act.set_status(DeviceStatus::Connecting);
    });
    actor.send(connecting).await.expect("send");
    actor
}

/// The most commands that can wait, see [`MAX_WAITING_CMDS`].
pub(crate) const MAX_WAITING: usize = MAX_WAITING_CMDS;

/// The number of commands that wait for a connect or for the command before.
pub(crate) async fn waiting_commands(actor: &DeviceAddr) -> usize {
    let waiting = Run(|act: &mut AppleTvActor| act.holds.waiting());
    actor.send(waiting).await.expect("send")
}

/// [`idle_actor`] that sends its events to `link`. Configurations to save are dropped.
pub(super) fn idle_actor_with(name: &str, link: mpsc::UnboundedSender<DeviceEvent>) -> DeviceAddr {
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::task::spawn_local(new_actor(name, link).into_task(rx));
    DeviceAddr::new(tx)
}

/// An actor that is not started.
fn new_actor(name: &str, link: mpsc::UnboundedSender<DeviceEvent>) -> AppleTvActor {
    let dir = std::env::temp_dir().join(format!(
        "uc-intg-appletv-actor-{name}-{}",
        std::process::id()
    ));
    let ctx = Arc::new(DeviceContext {
        client_name: "test".into(),
        store: FileStore::new(&dir),
        artwork: artwork_store(),
        press_and_hold: false,
    });
    let cfg = crate::config_store::tests::device();
    AppleTvActor::new(ActorStart {
        key: cfg.key.as_str().into(),
        cfg,
        cache: DeviceCache::default(),
        ctx,
        sink: EventSink {
            events: link,
            configs: mpsc::unbounded_channel().0,
        },
    })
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
struct Task(Slot, Arc<AtomicBool>);

impl Request for Task {
    type Reply = ();

    fn into_msg(self, reply: oneshot::Sender<()>) -> DeviceMsg {
        DeviceMsg::Run(Box::new(move |act, ctx| {
            act.run_task(self, ctx);
            let _ = reply.send(());
        }))
    }
}

impl AppleTvActor {
    fn run_task(&mut self, msg: Task, ctx: &mut Ctx<Self>) {
        let flag = DropFlag(msg.1);
        let slot = match msg.0 {
            Slot::NowPlaying => {
                let stream = futures::stream::poll_fn(move |_| {
                    let _ = &flag;
                    Poll::<Option<()>>::Pending
                });
                let h = ctx.spawn_stream(stream, |(), _, _| {});
                replace_handle(ctx, &mut self.timers.now_playing, h);
                return;
            }
            Slot::Missing => {
                // Own limit: the retry window does not end in the test.
                self.missing_network_end = Some(Instant::now() + LONG);
                &mut self.timers.missing
            }
            Slot::FirstState => &mut self.timers.first_state,
            Slot::Reconnect => &mut self.timers.reconnect,
            Slot::Connect => &mut self.timers.connect,
            Slot::MissingTry => &mut self.timers.missing_try,
        };
        let task = async move {
            let _flag = flag;
            std::future::pending::<()>().await;
        };
        *slot = Some(ctx.spawn(task, |(), _, _| {}));
    }
}

/// Runs a step of the actor and returns `missing_network_end.is_some()`.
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
    /// A pairing error because another device has the address.
    OtherDevice,
    ConnectFailed,
    Nothing,
}

impl Request for Step {
    type Reply = bool;

    fn into_msg(self, reply: oneshot::Sender<bool>) -> DeviceMsg {
        DeviceMsg::Run(Box::new(move |act, ctx| {
            let _ = reply.send(act.run_step(self, ctx));
        }))
    }
}

impl AppleTvActor {
    fn run_step(&mut self, msg: Step, ctx: &mut Ctx<Self>) -> bool {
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
            Step::PairingFailed => self.pairing_failed(true, ctx),
            Step::OtherDevice => self.pairing_failed(false, ctx),
            Step::ConnectFailed => self.connect_failed(Instant::now(), ctx),
            Step::Nothing => {}
        }
        self.missing_network_end.is_some()
    }
}

/// Start a task in `slot`. Returns its flag.
pub(super) async fn task(actor: &DeviceAddr, slot: Slot) -> Arc<AtomicBool> {
    let flag = Arc::new(AtomicBool::new(false));
    actor
        .send(Task(slot, Arc::clone(&flag)))
        .await
        .expect("send");
    flag
}

/// Stops the running connect, as a connect ends: its slot is free. In the handler that started
/// the connect, it stops it before its first poll, so the test does no IO.
pub(super) fn end_connect(act: &mut AppleTvActor, ctx: &mut Ctx<AppleTvActor>) {
    if let Some(handle) = act.timers.connect.take() {
        ctx.cancel(handle);
    }
}

/// Run `step`, then one more message, so that the actor has run a pass after it.
pub(super) async fn step(actor: &DeviceAddr, step: Step) -> bool {
    let r = actor.send(step).await.expect("send");
    actor.send(Step::Nothing).await.expect("send");
    r
}

#[tokio::test]
async fn streams_stop_on_replace_close_and_cancel() {
    local(async {
        let actor = idle_actor("streams");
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
    })
    .await;
}

/// Runs the function on the actor and returns its result.
pub(super) struct Run<F>(pub(super) F);

impl<F, R> Request for Run<F>
where
    F: FnOnce(&mut AppleTvActor) -> R + Send + 'static,
    R: Send + 'static,
{
    type Reply = R;

    fn into_msg(self, reply: oneshot::Sender<R>) -> DeviceMsg {
        DeviceMsg::Run(Box::new(move |act, _| {
            let _ = reply.send(self.0(act));
        }))
    }
}

/// [`Run`] without an answer.
impl<F, R> From<Run<F>> for DeviceMsg
where
    F: FnOnce(&mut AppleTvActor) -> R + Send + 'static,
{
    fn from(run: Run<F>) -> Self {
        Self::Run(Box::new(move |act, _| {
            let _ = run.0(act);
        }))
    }
}

/// Like [`Run`], with the actor context.
pub(super) struct RunCtx<F>(pub(super) F);

impl<F, R> Request for RunCtx<F>
where
    F: FnOnce(&mut AppleTvActor, &mut Ctx<AppleTvActor>) -> R + Send + 'static,
    R: Send + 'static,
{
    type Reply = R;

    fn into_msg(self, reply: oneshot::Sender<R>) -> DeviceMsg {
        DeviceMsg::Run(Box::new(move |act, ctx| {
            let _ = reply.send(self.0(act, ctx));
        }))
    }
}

/// [`RunCtx`] without an answer.
impl<F, R> From<RunCtx<F>> for DeviceMsg
where
    F: FnOnce(&mut AppleTvActor, &mut Ctx<AppleTvActor>) -> R + Send + 'static,
{
    fn from(run: RunCtx<F>) -> Self {
        Self::Run(Box::new(move |act, ctx| {
            let _ = run.0(act, ctx);
        }))
    }
}

/// The order in which test messages and callbacks ran.
type Order = Arc<Mutex<Vec<&'static str>>>;

/// A message that adds `what` to `order`.
fn log_msg(
    order: &Order,
    what: &'static str,
) -> Run<impl FnOnce(&mut AppleTvActor) + Send + use<>> {
    let order = Arc::clone(order);
    Run(move |_: &mut AppleTvActor| order.lock().expect("lock").push(what))
}

/// A polled entry becomes ready and a message comes, both before the next poll of the actor.
#[tokio::test]
async fn loop_runs_a_queued_message_before_a_ready_callback() {
    local(async {
        let actor = idle_actor("loop-order");
        let order = Order::default();
        let (done, ran) = oneshot::channel();
        let (ready, wait) = oneshot::channel::<()>();
        let log = Arc::clone(&order);
        actor
            .send(RunCtx(move |_: &mut AppleTvActor, ctx: &mut Ctx<_>| {
                ctx.spawn(wait, move |_, _, _| {
                    log.lock().expect("lock").push("callback");
                    let _ = done.send(());
                });
            }))
            .await
            .expect("send");
        // A pass after this message polls the entry.
        actor.send(Step::Nothing).await.expect("send");
        ready.send(()).expect("send");
        actor.do_send(log_msg(&order, "message"));
        ran.await.expect("callback");
        assert_eq!(vec!["message", "callback"], *order.lock().expect("lock"));
    })
    .await;
}

/// A callback sends a message to its own actor. The other futures of the pass run first.
#[tokio::test]
async fn loop_polls_all_entries_before_a_new_message() {
    local(async {
        let actor = idle_actor("loop-pass");
        let order = Order::default();
        let (log, own) = (Arc::clone(&order), actor.clone());
        let message = log_msg(&order, "message");
        actor.do_send(RunCtx(move |_: &mut AppleTvActor, ctx: &mut Ctx<_>| {
            let first = Arc::clone(&log);
            ctx.spawn(ready_rx(), move |_, _, _| {
                first.lock().expect("lock").push("first");
                own.do_send(message);
            });
            ctx.spawn(ready_rx(), move |_, _, _| {
                log.lock().expect("lock").push("second");
            });
        }));
        until("the message", || order.lock().expect("lock").len() == 3).await;
        assert_eq!(
            vec!["first", "second", "message"],
            *order.lock().expect("lock")
        );
    })
    .await;
}

/// A callback starts a future and sends a message to its own actor. The message comes first.
#[tokio::test]
async fn loop_polls_a_new_entry_after_the_mailbox() {
    local(async {
        let actor = idle_actor("loop-new");
        let order = Order::default();
        let (log, own) = (Arc::clone(&order), actor.clone());
        let message = log_msg(&order, "message");
        actor.do_send(RunCtx(move |_: &mut AppleTvActor, ctx: &mut Ctx<_>| {
            ctx.spawn(ready_rx(), move |_, _, ctx| {
                log.lock().expect("lock").push("outer");
                let inner = Arc::clone(&log);
                ctx.spawn(ready_rx(), move |_, _, _| {
                    inner.lock().expect("lock").push("inner");
                });
                own.do_send(message);
            });
        }));
        until("the inner callback", || {
            order.lock().expect("lock").len() == 3
        })
        .await;
        assert_eq!(
            vec!["outer", "message", "inner"],
            *order.lock().expect("lock")
        );
    })
    .await;
}

/// A callback wakes a future that the pass has already polled, and another task. Without a
/// start or cancel the actor yields, so the other task runs first.
#[tokio::test]
async fn loop_yields_after_a_pass_without_start_or_cancel() {
    local(async {
        let actor = idle_actor("loop-yield");
        let order = Order::default();
        let (wake_task, task_woken) = oneshot::channel::<()>();
        let log = Arc::clone(&order);
        let task = tokio::task::spawn_local(async move {
            let _ = task_woken.await;
            log.lock().expect("lock").push("task");
        });
        // Only orders the steps: the task waits on its channel.
        tokio::task::yield_now().await;
        let (wake_earlier, earlier) = oneshot::channel::<()>();
        let log = Arc::clone(&order);
        actor.do_send(RunCtx(move |_: &mut AppleTvActor, ctx: &mut Ctx<_>| {
            let first = Arc::clone(&log);
            ctx.spawn(earlier, move |_, _, _| {
                first.lock().expect("lock").push("earlier");
            });
            ctx.spawn(ready_rx(), move |_, _, _| {
                log.lock().expect("lock").push("waker");
                let _ = wake_task.send(());
                let _ = wake_earlier.send(());
            });
        }));
        until("the callbacks", || order.lock().expect("lock").len() == 3).await;
        task.await.expect("task");
        assert_eq!(
            vec!["waker", "task", "earlier"],
            *order.lock().expect("lock")
        );
    })
    .await;
}

#[tokio::test]
async fn loop_runs_nothing_after_stop() {
    local(async {
        // `Stop` as a message, with a polled entry that gets ready in the same task poll, and a
        // message after it.
        let actor = idle_actor("loop-stop-msg");
        let order = Order::default();
        let log = Arc::clone(&order);
        let (ready, wait) = oneshot::channel::<()>();
        actor
            .send(RunCtx(move |_: &mut AppleTvActor, ctx: &mut Ctx<_>| {
                ctx.spawn(wait, move |_, _, _| {
                    log.lock().expect("lock").push("callback");
                });
            }))
            .await
            .expect("send");
        // A pass after this message polls the entry.
        actor.send(Step::Nothing).await.expect("send");
        ready.send(()).expect("send");
        let (done, stopped) = oneshot::channel();
        actor.do_send(DeviceMsg::Stop {
            remove_cache: false,
            done: Some(done),
        });
        actor.do_send(log_msg(&order, "message"));
        // Without a handle the stop sends nothing: the channel ends with the actor.
        tokio::time::timeout(WAIT_LIMIT, stopped)
            .await
            .expect("the end of the stop")
            .expect_err("nothing is sent");
        assert!(!actor.connected());
        assert!(order.lock().expect("lock").is_empty());

        // `stop` in a callback, with a second ready callback.
        let actor = idle_actor("loop-stop-callback");
        let log = Arc::clone(&order);
        actor.do_send(RunCtx(move |_: &mut AppleTvActor, ctx: &mut Ctx<_>| {
            ctx.spawn(ready_rx(), |_, _, ctx| ctx.stop());
            ctx.spawn(ready_rx(), move |_, _, _| {
                log.lock().expect("lock").push("second");
            });
        }));
        until("the actor to stop", || !actor.connected()).await;
        assert!(order.lock().expect("lock").is_empty());
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn loop_ends_when_the_addresses_are_dropped_and_it_is_idle() {
    local(async {
        let (tx, rx) = mpsc::unbounded_channel();
        let mut task = tokio::task::spawn_local(new_actor("loop-end", no_link()).run(rx));
        let order = Order::default();
        let log = Arc::clone(&order);
        let later = move |_: &mut AppleTvActor, ctx: &mut Ctx<AppleTvActor>| {
            ctx.run_later(Duration::from_secs(1), move |_, _| {
                log.lock().expect("lock").push("later");
            });
        };
        tx.send(DeviceMsg::Run(Box::new(later))).expect("send");
        drop(tx);
        let start = Instant::now();
        // Own limit: paused time, before the timer ends at 1 s.
        let waiting = tokio::time::timeout(Duration::from_millis(500), &mut task).await;
        assert!(waiting.is_err(), "a timer is left");
        tokio::time::timeout(WAIT_LIMIT, task)
            .await
            .expect("loop ends")
            .expect("loop");
        assert_eq!(1, start.elapsed().as_secs());
        assert_eq!(vec!["later"], *order.lock().expect("lock"));
    })
    .await;
}

/// The messages use no coop budget, as in actix: after a full batch of messages, a ready
/// tokio future runs its callback.
#[tokio::test]
async fn loop_polls_the_futures_after_a_burst_of_messages() {
    local(async {
        let actor = idle_actor("loop-burst");
        let handled = Arc::new(AtomicUsize::new(0));
        let seen = Arc::new(AtomicUsize::new(usize::MAX));
        let (count, at) = (Arc::clone(&handled), Arc::clone(&seen));
        let (ready, wait) = oneshot::channel::<()>();
        actor
            .send(RunCtx(move |_: &mut AppleTvActor, ctx: &mut Ctx<_>| {
                ctx.spawn(wait, move |_, _, _| {
                    at.store(count.load(Ordering::Relaxed), Ordering::Relaxed);
                });
            }))
            .await
            .expect("send");
        ready.send(()).expect("send");
        for _ in 0..2 * MAX_MESSAGES_IN_A_ROW {
            let count = Arc::clone(&handled);
            actor.do_send(Run(move |_: &mut AppleTvActor| {
                count.fetch_add(1, Ordering::Relaxed);
            }));
        }
        actor.send(Step::Nothing).await.expect("send");
        assert_eq!(MAX_MESSAGES_IN_A_ROW, seen.load(Ordering::Relaxed));
    })
    .await;
}

/// After a full batch of messages the task yields: another task runs before the next batch.
#[tokio::test]
async fn loop_yields_after_a_burst_of_messages() {
    local(async {
        let actor = idle_actor("loop-burst-yield");
        actor.send(Step::Nothing).await.expect("send");
        let handled = Arc::new(AtomicUsize::new(0));
        let (wake, woken) = oneshot::channel::<()>();
        let count = Arc::clone(&handled);
        // Woken by the first message, so it runs after the first poll of the actor.
        let task = tokio::task::spawn_local(async move {
            let _ = woken.await;
            count.load(Ordering::Relaxed)
        });
        let mut wake = Some(wake);
        for _ in 0..2 * MAX_MESSAGES_IN_A_ROW {
            let count = Arc::clone(&handled);
            let wake = wake.take();
            actor.do_send(Run(move |_: &mut AppleTvActor| {
                count.fetch_add(1, Ordering::Relaxed);
                if let Some(wake) = wake {
                    let _ = wake.send(());
                }
            }));
        }
        let seen = task.await.expect("task");
        assert_eq!(MAX_MESSAGES_IN_A_ROW, seen);
    })
    .await;
}

#[tokio::test]
async fn siri_mode_change_without_connection_changes_nothing() {
    local(async {
        let actor = idle_actor("siri-mode");
        // Without a connection, a new computation would give false.
        let set = actor.send(Run(|act: &mut AppleTvActor| act.s.siri = true));
        set.await.expect("send");
        let mut cfg = crate::config_store::tests::device();
        cfg.siri_mode = SiriMode::Mrp;
        let update = actor.send(DeviceMsg::UpdateConfig(cfg));
        update.await.expect("send");
        let mode = actor.send(Run(|act: &mut AppleTvActor| act.cfg.siri_mode));
        assert_eq!(SiriMode::Mrp, mode.await.expect("send"));
        let siri = actor.send(Run(|act: &mut AppleTvActor| act.s.siri));
        assert!(siri.await.expect("send"), "not changed");
    })
    .await;
}

/// Another pairing id is handled like other credentials: a pairing error ends.
#[tokio::test]
async fn another_pairing_id_ends_a_pairing_error() {
    local(async {
        let actor = idle_actor("pairing-id");
        let fail = Run(|act: &mut AppleTvActor| act.set_status(DeviceStatus::AuthError));
        actor.send(fail).await.expect("send");
        let mut cfg = crate::config_store::tests::device();
        cfg.pairing_id = "aa:bb:cc:dd:ee:ff".into();
        let update = actor.send(DeviceMsg::UpdateConfig(cfg));
        update.await.expect("send");
        let status = actor.send(Run(|act: &mut AppleTvActor| act.status));
        assert_eq!(DeviceStatus::Disconnected, status.await.expect("send"));
    })
    .await;
}

/// A new configuration with another address.
pub(super) fn new_address() -> DeviceMsg {
    let mut cfg = crate::config_store::tests::device();
    cfg.address = Some("192.0.2.7".parse().expect("ip"));
    DeviceMsg::UpdateConfig(cfg)
}

/// A command with checked parameters, as a handler sends it. Panics on a command that the
/// library or the parse refuses.
pub(super) fn command(kind: EntityKind, cmd_id: &str, params: Value) -> Command {
    let (name, run) = entities::command::tests::typed(kind, cmd_id, params)
        .unwrap_or_else(|(_, e)| panic!("{cmd_id}: {e}"));
    Command { kind, name, run }
}

/// The actor looks connected, and the test holds the command lock like a running command.
pub(super) async fn connected_with_running_command(
    actor: &DeviceAddr,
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

pub(super) async fn status_and_want(actor: &DeviceAddr) -> (DeviceStatus, bool) {
    actor
        .send(Run(|act: &mut AppleTvActor| (act.status, act.want)))
        .await
        .unwrap()
}

#[tokio::test(start_paused = true)]
async fn disconnect_waits_for_the_running_command() {
    local(async {
        let actor = idle_actor("disconnect-wait");
        let guard = connected_with_running_command(&actor).await;
        actor.send(DeviceMsg::Disconnect).await.unwrap();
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
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn disconnect_waits_at_most_disconnect_wait() {
    local(async {
        let actor = idle_actor("disconnect-limit");
        let _guard = connected_with_running_command(&actor).await;
        actor.send(DeviceMsg::Disconnect).await.unwrap();
        // Part of the time check: just before the end of `DISCONNECT_WAIT`.
        tokio::time::sleep(DISCONNECT_WAIT.saturating_sub(Duration::from_millis(10))).await;
        assert_eq!(DeviceStatus::Connected, status_and_want(&actor).await.0);
        // Part of the time check: just after the end of `DISCONNECT_WAIT`.
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(DeviceStatus::Disconnected, status_and_want(&actor).await.0);
    })
    .await;
}

/// A command queued before `Disconnect` gets the lock first, but is not sent.
#[tokio::test(start_paused = true)]
async fn queued_command_does_not_delay_the_disconnect() {
    local(async {
        let actor = idle_actor("disconnect-queued");
        let guard = connected_with_running_command(&actor).await;
        // A join that has ended its wait lets the command go on to the lock.
        actor
            .send(Run(|act: &mut AppleTvActor| {
                act.mrp_join.send_replace(Some(Instant::now()));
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
        actor.send(DeviceMsg::Disconnect).await.unwrap();
        drop(guard);
        // Part of the time check: a command that runs keeps the lock for `SEND_AGAIN_DELAY`.
        tokio::time::sleep(SEND_AGAIN_DELAY / 4).await;
        assert_eq!(
            (DeviceStatus::Disconnected, false),
            status_and_want(&actor).await
        );
    })
    .await;
}

/// A loss during the `Disconnect` wait is the disconnect: the entities keep their state.
#[tokio::test(start_paused = true)]
async fn loss_during_the_disconnect_wait_keeps_the_state() {
    local(async {
        let actor = idle_actor("disconnect-loss");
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
        actor.send(DeviceMsg::Disconnect).await.unwrap();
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
    })
    .await;
}

/// Only the wait of the last `Disconnect` closes the connection.
#[tokio::test(start_paused = true)]
async fn older_disconnect_wait_does_not_close() {
    local(async {
        let actor = idle_actor("disconnect-twice");
        let _guard = connected_with_running_command(&actor).await;
        actor.send(DeviceMsg::Disconnect).await.unwrap();
        // Part of the time check: the second `Disconnect` comes in the wait of the first one.
        tokio::time::sleep(DISCONNECT_WAIT / 2).await;
        actor.send(DeviceMsg::Connect).await.unwrap();
        actor.send(DeviceMsg::Disconnect).await.unwrap();
        // Part of the time check: the wait of the first `Disconnect` has ended, the second one
        // runs.
        tokio::time::sleep(DISCONNECT_WAIT / 2 + Duration::from_millis(10)).await;
        assert_eq!(DeviceStatus::Connected, status_and_want(&actor).await.0);
        // Part of the time check: the wait of the second `Disconnect` has ended.
        tokio::time::sleep(DISCONNECT_WAIT / 2).await;
        assert_eq!(DeviceStatus::Disconnected, status_and_want(&actor).await.0);
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn connect_during_the_disconnect_wait_keeps_the_connection() {
    local(async {
        let actor = idle_actor("disconnect-connect");
        let guard = connected_with_running_command(&actor).await;
        actor.send(DeviceMsg::Disconnect).await.unwrap();
        actor.send(DeviceMsg::Connect).await.unwrap();
        drop(guard);
        // Time for a close at the end of the wait that must not come.
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(
            (DeviceStatus::Connected, true),
            status_and_want(&actor).await
        );
    })
    .await;
}

#[tokio::test]
async fn config_change_during_the_disconnect_wait_reconnects_on_connect() {
    local(async {
        let actor = idle_actor("disconnect-config");
        let guard = connected_with_running_command(&actor).await;
        actor.send(DeviceMsg::Disconnect).await.unwrap();
        actor.send(new_address()).await.unwrap();
        let stale = actor
            .send(Run(|act: &mut AppleTvActor| (act.status, act.stale_config)))
            .await
            .unwrap();
        assert_eq!((DeviceStatus::Connected, true), stale);
        actor.send(DeviceMsg::Connect).await.unwrap();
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
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn config_change_during_the_disconnect_wait_closes_after_it() {
    local(async {
        let actor = idle_actor("disconnect-config-close");
        let guard = connected_with_running_command(&actor).await;
        actor.send(DeviceMsg::Disconnect).await.unwrap();
        actor.send(new_address()).await.unwrap();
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
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn command_during_the_disconnect_wait_keeps_the_connection() {
    local(async {
        let actor = idle_actor("disconnect-command");
        let guard = connected_with_running_command(&actor).await;
        actor.send(DeviceMsg::Disconnect).await.unwrap();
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
    })
    .await;
}

/// What a standby found with its end must not change while connected: the status, `want`, the
/// handle count, and the counts of disconnects and closes.
async fn connection_counts(actor: &DeviceAddr) -> (DeviceStatus, bool, u64, u64, u64) {
    actor
        .send(Run(|act: &mut AppleTvActor| {
            (
                act.status,
                act.want,
                act.generation,
                act.disconnect_count(),
                act.close_count(),
            )
        }))
        .await
        .unwrap()
}

/// A standby found with its end while connected keeps the connection, as a `Connect` does:
/// nothing closes, and it counts no disconnect. It then reads the state again, as a `Connect`
/// does; that read needs a handle, which this test has not.
#[tokio::test(start_paused = true)]
async fn standby_end_keeps_the_connection_and_reads_the_state() {
    local(async {
        let actor = idle_actor("standby-end-connected");
        actor
            .send(Run(|act: &mut AppleTvActor| {
                act.want = true;
                act.set_status(DeviceStatus::Connected);
            }))
            .await
            .unwrap();
        let before = connection_counts(&actor).await;
        actor.send(DeviceMsg::StandbyEnded).await.unwrap();
        // Time for a close that must not come.
        tokio::time::sleep(DISCONNECT_WAIT).await;
        assert_eq!(before, connection_counts(&actor).await);
    })
    .await;
}

/// A standby found with its end while a connect runs keeps that connect: no new connect starts
/// and nothing closes. A command that waits for the connect runs when it has ended.
#[tokio::test(start_paused = true)]
async fn standby_end_keeps_a_running_connect() {
    local(async {
        let actor = connecting_actor("standby-end-connecting").await;
        let key = command(
            EntityKind::Remote,
            "send_cmd",
            serde_json::json!({ "command": "CURSOR_UP" }),
        );
        actor.send(key).await.unwrap().expect("accepted");
        let state = || {
            actor.send(Run(|act: &mut AppleTvActor| {
                (act.status, act.want, act.connects, act.close_count())
            }))
        };
        let before = state().await.unwrap();
        actor.send(DeviceMsg::StandbyEnded).await.unwrap();
        assert_eq!(before, state().await.unwrap(), "the connect goes on");
        let queue = || {
            actor.send(Run(|act: &mut AppleTvActor| {
                (
                    act.holds.waiting(),
                    act.cmd_lock.clone().try_lock_owned().is_ok(),
                )
            }))
        };
        assert_eq!((1, true), queue().await.unwrap(), "the key waits");
        actor
            .send(Run(|act: &mut AppleTvActor| {
                act.set_status(DeviceStatus::Connected);
            }))
            .await
            .unwrap();
        // Without a real connection the key fails and waits to be sent again.
        until_async_within(
            "the run of the key",
            SEND_AGAIN_DELAY / 4,
            async || queue().await.unwrap(),
            |&state| state == (0, false),
        )
        .await;
    })
    .await;
}

/// A standby found with its end in the wait of a `Disconnect` keeps the connection, as a
/// `Connect` in that wait does.
#[tokio::test(start_paused = true)]
async fn standby_end_in_a_disconnect_wait_keeps_the_connection() {
    local(async {
        let actor = idle_actor("standby-end-disconnect-wait");
        let guard = connected_with_running_command(&actor).await;
        actor.send(DeviceMsg::Disconnect).await.unwrap();
        assert_eq!(
            (DeviceStatus::Connected, false),
            status_and_want(&actor).await
        );
        actor.send(DeviceMsg::StandbyEnded).await.unwrap();
        drop(guard);
        // Time for a close at the end of the wait that must not come.
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(
            (DeviceStatus::Connected, true),
            status_and_want(&actor).await
        );
    })
    .await;
}
