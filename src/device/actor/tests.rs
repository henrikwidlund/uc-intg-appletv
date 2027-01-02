// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Test helpers for the actor, and tests of the parent module.

use super::connect::Refusal;
use super::ctx::tests::ready_rx;
use super::*;
use crate::apple_music::play::fake::FakeTv;
use crate::apple_music::{AppleMusic, Languages};
use crate::config_store::FileStore;
use crate::device::{Command, DeviceAddr, Request, SiriEvent};
use crate::panics::{PanicReport, Part};
use crate::test_support::{WAIT_LIMIT, artwork_store, until, until_async_within};
use ratv::mrp::{Command as MrpCommand, PlaybackState};
use serde_json::Value;
use std::cell::RefCell;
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

/// [`idle_actor_with`] with the features cell `features`, and with `press_and_hold` and the
/// developer token `tokens` in the context.
fn features_actor(
    name: &str,
    link: mpsc::UnboundedSender<DeviceEvent>,
    features: Rc<Cell<MediaFeatures>>,
    press_and_hold: bool,
    tokens: watch::Receiver<Option<DeveloperToken>>,
) -> DeviceAddr {
    let (tx, rx) = mpsc::unbounded_channel();
    let actor = new_actor_with(name, link, features, press_and_hold, tokens, music_off());
    tokio::task::spawn_local(actor.into_task(rx));
    DeviceAddr::new(tx)
}

/// The media player definitions that are queued, as JSON. Other events are dropped.
fn take_definitions(events: &mut mpsc::UnboundedReceiver<DeviceEvent>) -> Vec<Value> {
    std::iter::from_fn(|| events.try_recv().ok())
        .filter_map(|event| match event {
            DeviceEvent::MediaPlayer(entity) => Some(entity.definition()),
            _ => None,
        })
        .collect()
}

/// The definition of the media player of the test device with the name `name`.
fn definition(name: &str, press_and_hold: bool, features: MediaFeatures) -> Value {
    let mut cfg = crate::config_store::tests::device();
    cfg.name = name.into();
    media_player::entity(&cfg, press_and_hold, features).definition()
}

/// The name of the test device.
fn device_name() -> String {
    crate::config_store::tests::device().name
}

/// The features without volume control.
const NO_VOLUME: MediaFeatures = MediaFeatures {
    slider: false,
    keys: false,
    mute: false,
    ..MediaFeatures::ALL
};

/// The features under HDMI-CEC: only the volume keys and the mute toggle.
const CEC: MediaFeatures = MediaFeatures {
    slider: false,
    mute: false,
    ..MediaFeatures::ALL
};

/// A volume update: volume control as `available` reports it, with the HDMI-CEC capabilities.
fn volume_update(available: bool) -> Volume {
    let mut v = Volume::default();
    v.available = Some(available);
    v.capabilities = Some(ratv::mrp::VolumeCapabilities::RELATIVE);
    v
}

/// Apply a volume update with `available` and emit its changes, as the actor does for a
/// volume event.
fn report_volume(available: bool) -> Run<impl FnOnce(&mut AppleTvActor) + Send> {
    Run(move |act: &mut AppleTvActor| {
        let dirty = act.s.update_volume(&volume_update(available));
        act.emit(dirty);
    })
}

/// A message that makes the actor take a volume update with `available` and the HDMI-CEC
/// capabilities, as from MRP, and emit its changes. For tests outside the actor.
pub(crate) fn volume_control_msg(available: bool) -> DeviceMsg {
    report_volume(available).into()
}

/// The value of the features cell of the actor.
async fn cell(actor: &DeviceAddr) -> MediaFeatures {
    let read = Run(|act: &mut AppleTvActor| act.features.get());
    actor.send(read).await.expect("send")
}

/// A volume change sends one definition with the new features, and the same update again sends
/// none. The actor writes the features to the cell.
#[tokio::test]
async fn a_volume_change_sends_one_definition() {
    local(async {
        let (tx, mut events) = mpsc::unbounded_channel();
        let actor = idle_actor_with("features-volume", tx);
        actor.send(Step::Nothing).await.expect("send");
        let name = device_name();
        assert_eq!(
            vec![definition(&name, false, MediaFeatures::ALL)],
            take_definitions(&mut events),
            "the start definition"
        );
        actor.send(report_volume(true)).await.expect("send");
        actor.send(report_volume(true)).await.expect("send");
        assert_eq!(
            vec![definition(&name, false, CEC)],
            take_definitions(&mut events)
        );
        assert_eq!(CEC, cell(&actor).await);
    })
    .await;
}

/// The definition goes out before the changes of the update that changed the features.
#[tokio::test]
async fn the_definition_comes_before_the_changes_of_its_update() {
    local(async {
        let (tx, mut events) = mpsc::unbounded_channel();
        let actor = idle_actor_with("features-order", tx);
        actor.send(Step::Nothing).await.expect("send");
        take_seen(&mut events);
        actor.send(report_volume(false)).await.expect("send");
        assert_eq!(
            vec![Seen::MediaPlayer, Seen::Changes],
            take_seen(&mut events)
        );
    })
    .await;
}

/// A new item from Companion has no command list. Then MRP sends only the commands of the
/// item, which sets no dirty group: the definition still goes out.
#[tokio::test]
async fn a_command_list_change_alone_sends_the_definition() {
    local(async {
        let (tx, mut events) = mpsc::unbounded_channel();
        let actor = idle_actor_with("features-commands", tx);
        actor.send(Step::Nothing).await.expect("send");
        take_definitions(&mut events);
        let station = Run(|act: &mut AppleTvActor| {
            let mut np = NowPlaying::default();
            np.title = Some("Station".into());
            np.state = Some(PlaybackState::Playing);
            let dirty = act.s.update_companion_now_playing(&np);
            act.emit(dirty);
            np.commands = vec![MrpCommand::Play, MrpCommand::Pause];
            let dirty = act.s.update_now_playing(&np);
            act.emit(dirty);
            dirty
        });
        assert_eq!(Dirty::NONE, actor.send(station).await.expect("send"));
        let features = MediaFeatures {
            shuffle: false,
            repeat: false,
            ..MediaFeatures::ALL
        };
        assert_eq!(
            vec![definition(&device_name(), false, features)],
            take_definitions(&mut events)
        );
    })
    .await;
}

/// A connect without MRP clears the volume values and the command list: the features keep,
/// and no definition goes out.
#[tokio::test]
async fn a_connect_without_mrp_sends_no_definition() {
    local(async {
        let (tx, mut events) = mpsc::unbounded_channel();
        let actor = idle_actor_with("features-no-mrp", tx);
        actor.send(report_volume(false)).await.expect("send");
        take_definitions(&mut events);
        let no_mrp = Run(|act: &mut AppleTvActor| {
            let dirty = act.clear_protocol_state(Protocol::Mrp);
            act.emit(dirty);
        });
        actor.send(no_mrp).await.expect("send");
        assert_eq!(Vec::<Value>::new(), take_definitions(&mut events));
        assert_eq!(NO_VOLUME, cell(&actor).await);
    })
    .await;
}

/// A lost connection keeps the features, also `shuffle` and `repeat` that a station turned off,
/// and sends no definition.
#[tokio::test]
async fn a_disconnect_keeps_the_features() {
    local(async {
        let (tx, mut events) = mpsc::unbounded_channel();
        let actor = idle_actor_with("features-disconnect", tx);
        let connected = Run(|act: &mut AppleTvActor| {
            act.want = true;
            act.set_status(DeviceStatus::Connected);
        });
        actor.send(connected).await.expect("send");
        actor.send(report_volume(false)).await.expect("send");
        let station = Run(|act: &mut AppleTvActor| {
            let mut np = NowPlaying::default();
            np.title = Some("Station".into());
            np.commands = vec![MrpCommand::Play, MrpCommand::Pause];
            let dirty = act.s.update_now_playing(&np);
            act.emit(dirty);
        });
        actor.send(station).await.expect("send");
        let features = MediaFeatures {
            shuffle: false,
            repeat: false,
            ..NO_VOLUME
        };
        assert_eq!(features, cell(&actor).await);
        take_definitions(&mut events);
        step(&actor, Step::LostConnection).await;
        // The reconnect timer must not start a connect in the test.
        actor.send(Step::CancelTimers).await.expect("send");
        assert_eq!(Vec::<Value>::new(), take_definitions(&mut events));
        assert_eq!(features, cell(&actor).await);
    })
    .await;
}

/// A new actor reads the features of the cell, and sends them in its start definition.
#[tokio::test]
async fn a_new_actor_sends_the_features_of_the_cell() {
    local(async {
        let (tx, mut events) = mpsc::unbounded_channel();
        let features = Rc::new(Cell::new(NO_VOLUME));
        let actor = features_actor("features-new-actor", tx, features, false, no_token());
        actor.send(Step::Nothing).await.expect("send");
        assert_eq!(
            vec![definition(&device_name(), false, NO_VOLUME)],
            take_definitions(&mut events)
        );
        assert_eq!(NO_VOLUME, cell(&actor).await);
    })
    .await;
}

/// A developer token for the tests.
fn developer_token() -> DeveloperToken {
    DeveloperToken::parse("dev-token").expect("token")
}

/// A new actor takes the search features from the developer token, also when the cell has
/// other ones, and writes them to the cell.
#[tokio::test]
async fn a_new_actor_takes_the_search_features_of_the_token() {
    local(async {
        for (index, (cell_search, token)) in [
            (false, Some(developer_token())),
            (true, None),
            (true, Some(developer_token())),
        ]
        .into_iter()
        .enumerate()
        {
            let search = token.is_some();
            let (tx, mut events) = mpsc::unbounded_channel();
            let features = Rc::new(Cell::new(NO_VOLUME.with_search(cell_search)));
            let (_token, tokens) = watch::channel(token);
            let name = format!("features-search-start-{index}");
            let actor = features_actor(&name, tx, features, false, tokens);
            actor.send(Step::Nothing).await.expect("send");
            let expected = NO_VOLUME.with_search(search);
            assert_eq!(
                vec![definition(&device_name(), false, expected)],
                take_definitions(&mut events),
                "{index}"
            );
            assert_eq!(expected, cell(&actor).await, "{index}");
        }
    })
    .await;
}

/// A stored or removed developer token sends one definition with the new search features at
/// once, also without a connection, and writes the cell. Another token, with the search features
/// that the media player has, sends none.
#[tokio::test]
async fn a_token_change_sends_one_definition() {
    local(async {
        let (tx, mut events) = mpsc::unbounded_channel();
        let features = Rc::new(Cell::new(MediaFeatures::ALL));
        let (token, tokens) = watch::channel(None);
        let actor = features_actor("features-search-change", tx, features, false, tokens);
        actor.send(Step::Nothing).await.expect("send");
        take_definitions(&mut events);
        let status = Run(|act: &mut AppleTvActor| act.status);
        assert_eq!(
            DeviceStatus::Disconnected,
            actor.send(status).await.expect("send")
        );
        let search = MediaFeatures::ALL.with_search(true);
        token.send_replace(Some(developer_token()));
        actor.send(Step::Nothing).await.expect("send");
        token.send_replace(Some(DeveloperToken::parse("other").expect("token")));
        actor.send(Step::Nothing).await.expect("send");
        assert_eq!(
            vec![definition(&device_name(), false, search)],
            take_definitions(&mut events)
        );
        assert_eq!(search, cell(&actor).await);
        token.send_replace(None);
        actor.send(Step::Nothing).await.expect("send");
        assert_eq!(
            vec![definition(&device_name(), false, MediaFeatures::ALL)],
            take_definitions(&mut events)
        );
        assert_eq!(MediaFeatures::ALL, cell(&actor).await);
    })
    .await;
}

/// The watch of the developer token does not keep the actor alive: it ends when all addresses
/// are dropped, also while the sender of the token lives.
#[tokio::test]
async fn the_token_watch_does_not_keep_the_actor() {
    local(async {
        let (tx, _events) = mpsc::unbounded_channel();
        let features = Rc::new(Cell::new(MediaFeatures::ALL));
        let (token, tokens) = watch::channel(None);
        let (addr_tx, rx) = mpsc::unbounded_channel();
        let actor = new_actor_with(
            "features-search-end",
            tx,
            features,
            false,
            tokens,
            music_off(),
        );
        let task = tokio::task::spawn_local(actor.into_task(rx));
        drop(addr_tx);
        tokio::time::timeout(WAIT_LIMIT, task)
            .await
            .expect("the actor ends")
            .expect("no panic");
        token.send_replace(Some(developer_token()));
    })
    .await;
}

/// A name found on the network sends the definition with the new name and the features that
/// the media player has.
#[tokio::test]
async fn a_found_name_sends_the_definition_with_the_new_name() {
    local(async {
        let (tx, mut events) = mpsc::unbounded_channel();
        let actor = idle_actor_with("features-found-name", tx);
        actor.send(report_volume(false)).await.expect("send");
        take_definitions(&mut events);
        let found = Run(|act: &mut AppleTvActor| {
            let mut cfg = act.cfg.clone();
            cfg.name = "Kitchen".into();
            act.set_config(cfg);
        });
        actor.send(found).await.expect("send");
        assert_eq!(
            vec![definition("Kitchen", false, NO_VOLUME)],
            take_definitions(&mut events)
        );
    })
    .await;
}

/// With press-and-hold on, the start definition, a feature change, a change of the developer
/// token and a rename keep `press_and_hold` as the last feature.
#[tokio::test]
async fn start_and_rename_keep_press_and_hold() {
    local(async {
        let (tx, mut events) = mpsc::unbounded_channel();
        let features = Rc::new(Cell::new(MediaFeatures::ALL));
        let (token, tokens) = watch::channel(None);
        let actor = features_actor("features-hold", tx, features, true, tokens);
        actor.send(report_volume(false)).await.expect("send");
        token.send_replace(Some(developer_token()));
        actor.send(Step::Nothing).await.expect("send");
        let rename = Run(|act: &mut AppleTvActor| {
            let mut cfg = act.cfg.clone();
            cfg.name = "Kitchen".into();
            act.set_config(cfg);
        });
        actor.send(rename).await.expect("send");
        let name = device_name();
        let definitions = take_definitions(&mut events);
        let search = NO_VOLUME.with_search(true);
        assert_eq!(
            vec![
                definition(&name, true, MediaFeatures::ALL),
                definition(&name, true, NO_VOLUME),
                definition(&name, true, search),
                definition("Kitchen", true, search),
            ],
            definitions
        );
        for d in &definitions {
            assert_eq!(
                Some(&Value::from("press_and_hold")),
                d["features"].as_array().and_then(|f| f.last())
            );
        }
    })
    .await;
}

/// The feature check runs at each emit, also without a dirty group. Without a change of the
/// features it sends nothing and allocates nothing.
#[tokio::test]
async fn alloc_emit_without_a_feature_change() {
    local(async {
        let (tx, mut events) = mpsc::unbounded_channel();
        let actor = idle_actor_with("alloc-features", tx);
        actor.send(report_volume(true)).await.expect("send");
        take_seen(&mut events);
        let allocs = actor
            .send(Run(|act: &mut AppleTvActor| {
                crate::util::alloc_count::measure(|| act.emit(Dirty::NONE)).1
            }))
            .await
            .expect("send");
        assert_eq!(0, allocs.blocks, "{allocs:?}");
        assert_eq!(Vec::<Seen>::new(), take_seen(&mut events));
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

/// A device event without its data. A status has its `wanted` flag, and a password event and an
/// access event their value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Seen {
    Status(DeviceStatus, bool),
    Changes,
    MediaPlayer,
    PasswordNeeded(bool),
    AccessDenied(bool),
}

/// The status, change, definition, password and access events that are queued, without their data.
/// Changes in a row count once.
pub(super) fn take_seen(events: &mut mpsc::UnboundedReceiver<DeviceEvent>) -> Vec<Seen> {
    let mut seen: Vec<_> = std::iter::from_fn(|| events.try_recv().ok())
        .filter_map(|msg| match msg {
            DeviceEvent::Status { status, wanted, .. } => Some(Seen::Status(status, wanted)),
            DeviceEvent::Change(_) => Some(Seen::Changes),
            DeviceEvent::MediaPlayer(_) => Some(Seen::MediaPlayer),
            DeviceEvent::PasswordNeeded(needed) => Some(Seen::PasswordNeeded(needed)),
            DeviceEvent::AccessDenied(denied) => Some(Seen::AccessDenied(denied)),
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
                DeviceEvent::Change(_)
                | DeviceEvent::MediaPlayer(_)
                | DeviceEvent::PasswordNeeded(_)
                | DeviceEvent::AccessDenied(_)
                | DeviceEvent::Panic => None,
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
                    DeviceEvent::Change(_)
                    | DeviceEvent::MediaPlayer(_)
                    | DeviceEvent::PasswordNeeded(_)
                    | DeviceEvent::AccessDenied(_)
                    | DeviceEvent::Panic => None,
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
    let features = Rc::new(Cell::new(MediaFeatures::ALL));
    new_actor_with(name, link, features, false, no_token(), music_off())
}

/// A developer token that is not stored and does not change.
fn no_token() -> watch::Receiver<Option<DeveloperToken>> {
    watch::channel(None).1
}

/// Apple Music without a client, as the driver runs when the client cannot be built.
fn music_off() -> AppleMusic {
    AppleMusic {
        api: None,
        languages: Languages::Fixed(None),
    }
}

/// A fake that takes the calls of the runs in place of the Apple TV, see
/// [`AppleTvActor::fake_lane`]. It keeps each call when the call ends. A
/// [`Call::PlayMusic`](crate::device::commands::Call::PlayMusic) runs on [`Self::tv`]; each other
/// call succeeds at once.
pub(crate) struct FakeLane {
    pub(super) tv: FakeTv,
    calls: RefCell<Vec<crate::device::commands::Call>>,
}

impl FakeLane {
    /// Run `call`. `music`: how the song read of a play starts its session. `learned`: what the
    /// song read learned.
    #[expect(clippy::future_not_send, reason = "the fake is not `Sync`")]
    pub(super) async fn exec(
        &self,
        call: crate::device::commands::Call,
        music: &mut Option<crate::apple_music::browse::SessionStart>,
        learned: &mut Option<crate::apple_music::browse::Learned>,
    ) -> Result<(), crate::device::commands::CallError> {
        let result = match &call {
            crate::device::commands::Call::PlayMusic(play) => {
                let (result, read) = Box::pin(self.tv.play(play, music.take())).await;
                *learned = read;
                result
            }
            _ => Ok(()),
        };
        self.calls.borrow_mut().push(call);
        result
    }
}

/// An actor whose runs go to a [`FakeLane`] with `tv`, with Apple Music on and the fake Apple
/// API `api`. The Apple TV is on and looks connected. Keep the token sender: the actor reads the
/// token from it.
pub(super) fn fake_lane_actor(
    name: &str,
    api: crate::apple_music::api::Api,
    tv: FakeTv,
) -> (DeviceAddr, watch::Sender<Option<DeveloperToken>>) {
    let music = AppleMusic {
        api: Some(api),
        languages: Languages::Fixed(None),
    };
    let token = DeveloperToken::parse("dev-token").expect("token");
    let (token_tx, tokens) = watch::channel(Some(token));
    let features = Rc::new(Cell::new(MediaFeatures::ALL));
    let mut actor = new_actor_with(name, no_link(), features, false, tokens, music);
    actor.fake_lane = Some(Rc::new(FakeLane {
        tv,
        calls: RefCell::default(),
    }));
    actor.want = true;
    actor.set_status(DeviceStatus::Connected);
    actor.s.power = Power::On;
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::task::spawn_local(actor.into_task(rx));
    (DeviceAddr::new(tx), token_tx)
}

/// The calls that ended on the [`FakeLane`] of `actor`, and the queues that reached its ratv call,
/// each since the last call.
pub(super) async fn fake_lane_got(
    actor: &DeviceAddr,
) -> (
    Vec<crate::device::commands::Call>,
    Vec<crate::apple_music::play::Queue>,
) {
    let got = Run(|act: &mut AppleTvActor| {
        let lane = act.fake_lane.as_ref().expect("a fake lane");
        (lane.calls.take(), lane.tv.got())
    });
    actor.send(got).await.expect("send")
}

/// [`new_actor`] with the features cell `features`, and with `press_and_hold`, the developer
/// token `tokens` and Apple Music `music` in the context.
pub(super) fn new_actor_with(
    name: &str,
    link: mpsc::UnboundedSender<DeviceEvent>,
    features: Rc<Cell<MediaFeatures>>,
    press_and_hold: bool,
    tokens: watch::Receiver<Option<DeveloperToken>>,
    music: AppleMusic,
) -> AppleTvActor {
    let dir = std::env::temp_dir().join(format!(
        "uc-intg-appletv-actor-{name}-{}",
        std::process::id()
    ));
    let ctx = Arc::new(DeviceContext {
        client_name: "test".into(),
        store: FileStore::new(&dir),
        artwork: artwork_store(),
        press_and_hold,
        developer_token: tokens,
        apple_music: music,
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
        features,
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

/// The password error of an MRP connect without a password.
pub(super) fn required() -> ratv::Error {
    ratv_airplay::Error::PasswordRequired.into()
}

/// The password error of an MRP connect with a password that the Apple TV does not accept.
pub(super) fn rejected() -> ratv::Error {
    ratv_airplay::Error::PasswordRejected.into()
}

/// The password error of an MRP connect after the Apple TV locked its password check.
pub(super) fn locked() -> ratv::Error {
    ratv_airplay::Error::PasswordLocked.into()
}

/// The error of an MRP connect to an Apple TV that allows only people of its home.
pub(super) fn access_denied() -> ratv::Error {
    ratv::Error::Airplay(ratv_airplay::Error::AccessDenied)
}

/// Makes one of the password errors.
pub(super) type MakeError = fn() -> ratv::Error;

/// The Companion and the AirPlay endpoint of a device.
pub(super) fn both_endpoints() -> Endpoints {
    let addr = |s: &str| Some(s.parse().expect("address"));
    Endpoints::new(addr("192.0.2.6:49153"), addr("192.0.2.6:7000"))
}

/// What the password tests read of an actor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Mrp {
    refused: Option<Refused>,
    /// The mark of the device.
    needed: bool,
    /// The timer of the tries of the missing protocols is set.
    timer: bool,
}

impl Mrp {
    /// Nothing is refused, and the device has no mark.
    pub(super) const fn allowed(timer: bool) -> Self {
        Self {
            refused: None,
            needed: false,
            timer,
        }
    }

    /// The Apple TV refused `password`: the device is marked, and no try is planned.
    pub(super) const fn marked(password: Option<AirplayPassword>) -> Self {
        Self {
            refused: Some(Refused(password)),
            needed: true,
            timer: false,
        }
    }

    /// The Apple TV refused `password`, which is not the one of the configuration: no mark.
    pub(super) const fn earlier(password: Option<AirplayPassword>, timer: bool) -> Self {
        Self {
            refused: Some(Refused(password)),
            needed: false,
            timer,
        }
    }

    /// As `self`, with the mark from before.
    pub(super) fn still_marked(self) -> Self {
        Self {
            needed: true,
            ..self
        }
    }
}

/// The values of [`Mrp`] of `act`.
pub(super) fn mrp(act: &AppleTvActor) -> Mrp {
    Mrp {
        refused: act.refused.clone(),
        needed: act.password_needed,
        timer: act.timers.missing.is_some(),
    }
}

/// `text` as a stored AirPlay password. `None`: no password.
pub(super) fn stored(text: Option<&str>) -> Option<AirplayPassword> {
    text.and_then(crate::config_store::tests::password)
}

/// The configuration of `act` with the AirPlay password `text`.
pub(super) fn with_password(act: &AppleTvActor, text: &str) -> DeviceConfig {
    DeviceConfig {
        airplay_password: stored(Some(text)),
        ..act.cfg.clone()
    }
}

/// The values of the password events in `seen`.
pub(super) fn marks(seen: &[Seen]) -> Vec<bool> {
    seen.iter()
        .filter_map(|event| match event {
            Seen::PasswordNeeded(needed) => Some(*needed),
            _ => None,
        })
        .collect()
}

/// What the access tests read of an actor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Access {
    /// The Apple TV refused the access, and no MRP connect starts.
    denied: bool,
    /// The mark of the device.
    marked: bool,
    /// The timer of the tries of the missing protocols is set.
    timer: bool,
}

impl Access {
    /// Nothing is refused, and the device has no mark.
    pub(super) const fn allowed(timer: bool) -> Self {
        Self {
            denied: false,
            marked: false,
            timer,
        }
    }

    /// The Apple TV refused the access: the device is marked, and no try is planned.
    pub(super) const MARKED: Self = Self {
        denied: true,
        marked: true,
        timer: false,
    };

    /// MRP is tried again after a refusal: the mark stays.
    pub(super) const fn tried(timer: bool) -> Self {
        Self {
            denied: false,
            marked: true,
            timer,
        }
    }
}

/// The values of [`Access`] of `act`.
pub(super) fn access(act: &AppleTvActor) -> Access {
    Access {
        denied: act.access_denied,
        marked: act.access_marked,
        timer: act.timers.missing.is_some(),
    }
}

/// The values of the access events in `seen`.
pub(super) fn access_marks(seen: &[Seen]) -> Vec<bool> {
    seen.iter()
        .filter_map(|event| match event {
            Seen::AccessDenied(denied) => Some(*denied),
            _ => None,
        })
        .collect()
}

/// [`connected_without_mrp`], then a try of MRP ends with an access refusal: the device is
/// marked.
pub(super) fn deny(act: &mut AppleTvActor, ctx: &mut Ctx<AppleTvActor>, password: Option<&str>) {
    connected_without_mrp(act, password);
    act.missing_failed(&access_denied(), stored(password), false, ctx);
    assert_eq!(Access::MARKED, access(act));
}

/// Whether the first call of a connect that starts now has the AirPlay endpoint. `None`: the
/// connect searches first.
pub(super) fn first_call_airplay(act: &AppleTvActor) -> Option<bool> {
    act.connect_plan()
        .first_call()
        .map(|ep| ep.airplay.is_some())
}

/// A state of the connection that a test without a handle can show.
#[derive(Clone, Copy, Debug)]
pub(super) enum At {
    /// No connection, and none is wanted.
    NotConnected,
    /// Connected and wanted.
    Connected,
    /// Connected, in the wait of a `Disconnect`.
    DisconnectWait,
    /// A connect is shown, without a connect that runs.
    Connecting,
}

impl At {
    pub(super) const ALL: [Self; 4] = [
        Self::NotConnected,
        Self::Connected,
        Self::DisconnectWait,
        Self::Connecting,
    ];
}

/// Put `act` in the state `at`.
pub(super) fn put(act: &mut AppleTvActor, at: At) {
    let (want, status) = match at {
        At::NotConnected => (false, DeviceStatus::Disconnected),
        At::Connected => (true, DeviceStatus::Connected),
        At::DisconnectWait => (false, DeviceStatus::Connected),
        At::Connecting => (true, DeviceStatus::Connecting),
    };
    act.want = want;
    act.set_status(status);
}

/// Give `act` the stored AirPlay password `password`, the last endpoints of both services, and
/// a wanted connection. The actor has no handle, so MRP counts as missing.
pub(super) fn connected_without_mrp(act: &mut AppleTvActor, password: Option<&str>) {
    act.cfg.airplay_password = stored(password);
    act.endpoints = Some(both_endpoints());
    put(act, At::Connected);
}

/// [`connected_without_mrp`], then a try of MRP ends with the password error `e`: the device
/// is marked.
pub(super) fn refuse(
    act: &mut AppleTvActor,
    ctx: &mut Ctx<AppleTvActor>,
    password: Option<&str>,
    e: &ratv::Error,
) {
    connected_without_mrp(act, password);
    act.missing_failed(e, stored(password), false, ctx);
    assert_eq!(Mrp::marked(stored(password)), mrp(act));
}

/// Runs `setup` and then `test` on a new actor, each in one turn of the actor. Returns the
/// result of `test` and the events that the actor sent to the link during it.
pub(super) async fn after<R: Send + 'static>(
    name: &str,
    setup: impl FnOnce(&mut AppleTvActor, &mut Ctx<AppleTvActor>) + Send + 'static,
    test: impl FnOnce(&mut AppleTvActor, &mut Ctx<AppleTvActor>) -> R + Send + 'static,
) -> (R, Vec<Seen>) {
    let (tx, mut events) = mpsc::unbounded_channel();
    let actor = idle_actor_with(name, tx);
    actor.send(RunCtx(setup)).await.expect("send");
    take_seen(&mut events);
    let result = actor.send(RunCtx(test)).await.expect("send");
    (result, take_seen(&mut events))
}

/// A connect request while nothing is refused starts no try of the missing protocols: tries
/// that a pairing error stopped stay stopped.
#[tokio::test]
async fn an_ask_with_an_empty_refused_value_starts_no_try() {
    local(async {
        for password in [None, Some("secret")] {
            let (state, seen) = after(
                &format!("ask-empty-{}", password.is_some()),
                move |act, _| connected_without_mrp(act, password),
                |act, ctx| {
                    act.dispatch(DeviceMsg::Connect, ctx);
                    (mrp(act), act.missing_running)
                },
            )
            .await;
            assert_eq!((Mrp::allowed(false), false), state, "{password:?}");
            assert_eq!(Vec::<Seen>::new(), seen, "{password:?}");
        }
    })
    .await;
}

/// The state after `msg` for a device whose Apple TV refused the stored password with the error
/// of `make`, in the state `at`: the values of [`Mrp`], [`first_call_airplay`], and whether a
/// try of the missing protocols runs. Also returns the password events of `msg`.
async fn ask_with_a_refused_password(
    name: &str,
    make: MakeError,
    at: At,
    msg: DeviceMsg,
) -> ((Mrp, Option<bool>, bool), Vec<bool>) {
    let (state, seen) = after(
        name,
        move |act, ctx| {
            refuse(act, ctx, Some("secret"), &make());
            put(act, at);
        },
        move |act, ctx| {
            act.dispatch(msg, ctx);
            let state = (mrp(act), first_call_airplay(act), act.missing_running);
            // Stops a connect that the message started, so the test does no IO.
            act.close(ctx);
            state
        },
    )
    .await;
    (state, marks(&seen))
}

/// A Remote that asks for a device whose Apple TV did not accept the stored password, or
/// locked its check, starts no MRP connect: the refused password and the mark stay, no try
/// starts, and a connect has no AirPlay endpoint.
#[tokio::test]
async fn a_remote_that_asks_sends_no_stored_password_again() {
    local(async {
        let kept = (Mrp::marked(stored(Some("secret"))), Some(false), false);
        for (error, make) in [("rejected", rejected as MakeError), ("locked", locked)] {
            for at in At::ALL {
                let name = format!("ask-stored-{error}-{at:?}");
                let state = ask_with_a_refused_password(&name, make, at, DeviceMsg::Connect).await;
                assert_eq!((kept.clone(), Vec::new()), state, "{name}");
            }
        }
    })
    .await;
}

/// A command that finds the end of a standby counts as a Remote that asks: a refused stored
/// password is not sent again.
#[tokio::test]
async fn a_standby_end_that_a_command_finds_sends_no_stored_password_again() {
    local(async {
        let kept = (Mrp::marked(stored(Some("secret"))), Some(false), false);
        for at in [At::Connected, At::DisconnectWait] {
            let name = format!("standby-end-stored-{at:?}");
            let state =
                ask_with_a_refused_password(&name, rejected, at, DeviceMsg::StandbyEnded).await;
            assert_eq!((kept.clone(), Vec::new()), state, "{name}");
        }
    })
    .await;
}

/// The rule is by the value that was refused, not by the kind of the error: after the error of
/// a needed password for a connect that had a stored password, a Remote that asks starts no
/// MRP connect.
#[tokio::test]
async fn a_required_error_with_a_stored_password_is_not_tried_when_a_remote_asks() {
    local(async {
        let kept = (Mrp::marked(stored(Some("secret"))), Some(false), false);
        for at in At::ALL {
            let name = format!("ask-required-stored-{at:?}");
            let state = ask_with_a_refused_password(&name, required, at, DeviceMsg::Connect).await;
            assert_eq!((kept.clone(), Vec::new()), state, "{name}");
        }
    })
    .await;
}

/// The states after `msg` for a device without a stored password whose Apple TV asked for one,
/// in the state `at`: after the message, with [`first_call_airplay`] and `want`; when the
/// tries run, which for a connect is at its end; and after the next try ended with the same
/// error. Also returns the password events of all of it.
async fn ask_without_a_password(
    name: &str,
    at: At,
    msg: DeviceMsg,
) -> (((Mrp, Option<bool>, bool), Mrp, Mrp), Vec<bool>) {
    let (state, seen) = after(
        name,
        move |act, ctx| {
            refuse(act, ctx, None, &required());
            put(act, at);
        },
        move |act, ctx| {
            act.dispatch(msg, ctx);
            let asked = (mrp(act), first_call_airplay(act), act.want);
            if matches!(at, At::NotConnected | At::Connecting) {
                // The connect ends with a handle without MRP, and the tries start.
                end_connect(act, ctx);
                act.start_missing(None, ctx);
            }
            let tried = mrp(act);
            act.missing_failed(&required(), None, false, ctx);
            let stopped = mrp(act);
            // Stops what the message started, so the test does no IO.
            act.close(ctx);
            (asked, tried, stopped)
        },
    )
    .await;
    (state, marks(&seen))
}

/// A Remote that asks for a device without a stored password tries MRP again after a password
/// error: the connect sends no password. The mark stays during the try, and the same error
/// stops the tries again.
#[tokio::test]
async fn a_remote_that_asks_tries_mrp_of_a_device_without_a_password() {
    local(async {
        for at in At::ALL {
            let name = format!("ask-no-password-{at:?}");
            let (state, events) = ask_without_a_password(&name, at, DeviceMsg::Connect).await;
            // A connection tries at once. A connect has the AirPlay endpoint, or gets the try
            // at its end.
            let at_once = matches!(at, At::Connected | At::DisconnectWait);
            let asked = Mrp::allowed(at_once).still_marked();
            let tried = Mrp::allowed(true).still_marked();
            assert_eq!(
                ((asked, Some(true), true), tried, Mrp::marked(None)),
                state,
                "{name}"
            );
            assert_eq!(Vec::<bool>::new(), events, "{name}: the mark stays");
        }
    })
    .await;
}

/// A command that finds the end of a standby counts as a Remote that asks: a device without a
/// stored password tries MRP again.
#[tokio::test]
async fn a_standby_end_that_a_command_finds_tries_mrp_of_a_device_without_a_password() {
    local(async {
        for at in [At::Connected, At::DisconnectWait] {
            let name = format!("standby-end-no-password-{at:?}");
            let (state, events) = ask_without_a_password(&name, at, DeviceMsg::StandbyEnded).await;
            let tried = || Mrp::allowed(true).still_marked();
            assert_eq!(
                ((tried(), Some(true), true), tried(), Mrp::marked(None)),
                state,
                "{name}"
            );
            assert_eq!(Vec::<bool>::new(), events, "{name}: the mark stays");
        }
    })
    .await;
}

/// A password that the Apple TV refused is tried again when the user stores it after another
/// password.
#[tokio::test]
async fn a_refused_password_stored_again_is_tried() {
    local(async {
        let (state, seen) = after(
            "stored-again-after-another",
            |act, ctx| refuse(act, ctx, Some("first"), &rejected()),
            |act, ctx| {
                act.update_config(with_password(act, "second"), ctx);
                let second = mrp(act);
                // The try with the second password ends.
                act.missing_failed(&rejected(), stored(Some("second")), false, ctx);
                let refused = mrp(act);
                act.update_config(with_password(act, "first"), ctx);
                (
                    second,
                    refused,
                    mrp(act),
                    act.mrp_allowed(),
                    act.missing_step,
                )
            },
        )
        .await;
        let refused = Mrp::marked(stored(Some("second")));
        assert_eq!(
            (Mrp::allowed(true), refused, Mrp::allowed(true), true, 0),
            state
        );
        assert_eq!(vec![false, true, false], marks(&seen));
    })
    .await;
}

/// The stored password, entered again: the message clears the refused password and the mark,
/// and the password is tried as the state of the device allows. The configuration stays.
#[tokio::test]
async fn the_same_password_stored_again_is_tried() {
    local(async {
        // Connected without MRP and wanted: a try now, with the waits from the start. A
        // password error of it marks the device again and starts no further try.
        let (state, seen) = after(
            "same-password-connected",
            |act, ctx| {
                refuse(act, ctx, Some("secret"), &rejected());
                act.missing_step = 4;
            },
            |act, ctx| {
                let version = act.cfg_version;
                act.dispatch(DeviceMsg::PasswordStored, ctx);
                let tried = (mrp(act), act.missing_step, act.status);
                act.missing_failed(&rejected(), stored(Some("secret")), false, ctx);
                (tried, mrp(act), act.cfg_version == version)
            },
        )
        .await;
        let tried = (Mrp::allowed(true), 0, DeviceStatus::Connected);
        let again = Mrp::marked(stored(Some("secret")));
        assert_eq!((tried, again, true), state);
        assert_eq!(vec![false, true], marks(&seen));

        // The other states: whether the timer of the tries is set after the message, and the
        // number of connects started.
        for (at, running, timer) in [
            // A try runs: it is the try.
            (At::Connected, true, false),
            // No try while not wanted. The timer is for a request or a command in the wait.
            (At::DisconnectWait, false, true),
            // The connect gets the join or a try at its end.
            (At::Connecting, false, false),
            // The next connect uses the password.
            (At::NotConnected, false, false),
        ] {
            let name = format!("same-password-{at:?}-{running}");
            let (state, seen) = after(
                &name,
                move |act, ctx| {
                    refuse(act, ctx, Some("secret"), &rejected());
                    put(act, at);
                    act.missing_running = running;
                },
                |act, ctx| {
                    act.dispatch(DeviceMsg::PasswordStored, ctx);
                    (mrp(act), act.connects, first_call_airplay(act))
                },
            )
            .await;
            assert_eq!((Mrp::allowed(timer), 0, Some(true)), state, "{name}");
            assert_eq!(vec![false], marks(&seen), "{name}");
        }

        // MRP open: nothing starts.
        let (state, _) = after(
            "same-password-mrp-open",
            |act, _| connected_without_mrp(act, Some("secret")),
            |act, ctx| {
                act.password_stored(true, ctx);
                (mrp(act), act.connects, act.status)
            },
        )
        .await;
        assert_eq!((Mrp::allowed(false), 0, DeviceStatus::Connected), state);

        // The play/pause option changes before the message: the device connects again without
        // MRP, and that connect gets the try at its end.
        let other_option = |act: &AppleTvActor| DeviceConfig {
            play_pause_key: !act.cfg.play_pause_key,
            ..act.cfg.clone()
        };
        let (state, seen) = after(
            "same-password-after-option",
            |act, ctx| refuse(act, ctx, Some("secret"), &rejected()),
            move |act, ctx| {
                act.update_config(other_option(act), ctx);
                let connecting = (mrp(act), first_call_airplay(act), act.connects);
                act.dispatch(DeviceMsg::PasswordStored, ctx);
                let stored = mrp(act);
                // The connect ends with a handle without MRP.
                end_connect(act, ctx);
                act.start_missing(None, ctx);
                let ended = mrp(act);
                act.close(ctx);
                (connecting, stored, ended)
            },
        )
        .await;
        let connecting = (Mrp::marked(stored(Some("secret"))), Some(false), 1);
        assert_eq!((connecting, Mrp::allowed(false), Mrp::allowed(true)), state);
        assert_eq!(vec![false], marks(&seen));

        // The option changes after the message: the connect has the AirPlay endpoint.
        let (state, seen) = after(
            "same-password-before-option",
            |act, ctx| refuse(act, ctx, Some("secret"), &rejected()),
            move |act, ctx| {
                act.dispatch(DeviceMsg::PasswordStored, ctx);
                act.update_config(other_option(act), ctx);
                let state = (mrp(act), first_call_airplay(act), act.connects);
                act.close(ctx);
                state
            },
        )
        .await;
        assert_eq!((Mrp::allowed(false), Some(true), 1), state);
        assert_eq!(vec![false], marks(&seen));
    })
    .await;
}

/// Another password together with another address connects again as for a new address, with
/// the new password, and the mark ends.
#[tokio::test]
async fn a_new_password_with_a_new_address_reconnects_and_clears_the_mark() {
    use ratv::ExposeSecret;
    local(async {
        let (state, seen) = after(
            "new-password-and-address",
            |act, ctx| refuse(act, ctx, Some("old"), &rejected()),
            |act, ctx| {
                let cfg = DeviceConfig {
                    address: Some("192.0.2.7".parse().expect("ip")),
                    ..with_password(act, "new")
                };
                act.update_config(cfg, ctx);
                let password = act.client_options().0.airplay_password;
                let state = (
                    mrp(act),
                    act.status,
                    act.connects,
                    act.endpoints,
                    act.connect_plan().second_call(both_endpoints(), false),
                    password.map(|p| p.expose_secret().to_owned()),
                );
                act.close(ctx);
                state
            },
        )
        .await;
        let connecting = DeviceStatus::Connecting;
        let found = Some(both_endpoints());
        let password = Some("new".to_owned());
        assert_eq!(
            (Mrp::allowed(false), connecting, 1, None, found, password),
            state
        );
        assert_eq!(vec![false], marks(&seen));
    })
    .await;
}

/// The configuration of `act` with another pairing id, or with another address.
fn other_target(act: &AppleTvActor, pairing: bool) -> DeviceConfig {
    let mut cfg = act.cfg.clone();
    if pairing {
        cfg.pairing_id = "aa:bb:cc:dd:ee:ff".into();
    } else {
        cfg.address = Some("192.0.2.7".parse().expect("ip"));
    }
    cfg
}

/// Another pairing or address allows MRP for the next connect, which has the AirPlay endpoint.
/// A password error of that connect marks the device again, and MRP is left out again.
#[tokio::test]
async fn a_new_pairing_or_address_tries_mrp_once() {
    local(async {
        for pairing in [true, false] {
            let (state, seen) = after(
                &format!("new-target-once-{pairing}"),
                |act, ctx| refuse(act, ctx, Some("secret"), &rejected()),
                move |act, ctx| {
                    act.update_config(other_target(act, pairing), ctx);
                    let found = both_endpoints();
                    let tried = act.connect_plan().second_call(found, false);
                    let connects = act.connects;
                    // The connect ends with a password error of MRP.
                    end_connect(act, ctx);
                    let used = act.cfg.airplay_password.clone();
                    let refusal = act.password_refused(&rejected(), used, false, ctx);
                    let after = act.connect_plan().second_call(found, false);
                    let state = (tried, connects, refusal, mrp(act), after);
                    act.close(ctx);
                    state
                },
            )
            .await;
            let both = both_endpoints();
            let companion = Endpoints::new(both.companion, None);
            let marked = Mrp::marked(stored(Some("secret")));
            assert_eq!(
                (Some(both), 1, Refusal::Marked, marked, Some(companion)),
                state,
                "pairing: {pairing}"
            );
            assert_eq!(vec![false, true], marks(&seen), "pairing: {pairing}");
        }
    })
    .await;
}

/// Another pairing or address ends the mark and the refused password, also of a device that is
/// not wanted.
#[tokio::test]
async fn a_new_pairing_or_address_clears_the_mark() {
    local(async {
        for pairing in [true, false] {
            for at in [At::Connected, At::DisconnectWait, At::NotConnected] {
                let name = format!("new-target-mark-{pairing}-{at:?}");
                let (state, seen) = after(
                    &name,
                    move |act, ctx| {
                        refuse(act, ctx, Some("secret"), &rejected());
                        put(act, at);
                    },
                    move |act, ctx| {
                        act.update_config(other_target(act, pairing), ctx);
                        let state = (mrp(act), act.connects);
                        act.close(ctx);
                        state
                    },
                )
                .await;
                // Only a wanted device connects again.
                let connects = u64::from(matches!(at, At::Connected));
                assert_eq!((Mrp::allowed(false), connects), state, "{name}");
                assert_eq!(vec![false], marks(&seen), "{name}");
            }
        }
    })
    .await;
}

/// Another password for a device that is connected without MRP and wanted starts a try of the
/// missing protocols at once, with the waits from the start. The connection stays: nothing
/// closes, and no connect starts.
#[tokio::test]
async fn a_new_password_tries_mrp_at_once() {
    local(async {
        let (state, seen) = after(
            "new-password-at-once",
            |act, ctx| {
                refuse(act, ctx, Some("old"), &rejected());
                act.missing_step = 4;
            },
            |act, ctx| {
                let before = (act.generation, act.connects, act.close_count());
                act.update_config(with_password(act, "new"), ctx);
                let kept = before == (act.generation, act.connects, act.close_count());
                let shown = *act.status_tx.borrow();
                (mrp(act), act.missing_step, act.status, shown, kept)
            },
        )
        .await;
        let connected = DeviceStatus::Connected;
        assert_eq!((Mrp::allowed(true), 0, connected, connected, true), state);
        assert_eq!(vec![Seen::PasswordNeeded(false)], seen);
    })
    .await;
}

/// Another password while a try runs: the try goes on. When it ends without MRP, the next try
/// starts at once with the waits from the start, after a password error and after another
/// error. Its password error sets no mark.
#[tokio::test]
async fn a_new_password_during_a_try_starts_a_new_try() {
    local(async {
        for password_error in [true, false] {
            let (state, seen) = after(
                &format!("new-password-during-try-{password_error}"),
                |act, ctx| {
                    connected_without_mrp(act, Some("old"));
                    act.missing_running = true;
                    act.missing_step = 3;
                    act.schedule_missing(ctx);
                },
                move |act, ctx| {
                    act.update_config(with_password(act, "new"), ctx);
                    let running = (mrp(act), act.missing_step);
                    // The try ends.
                    act.missing_running = false;
                    let e = if password_error {
                        rejected()
                    } else {
                        ratv::Error::NoEndpoints
                    };
                    act.missing_failed(&e, stored(Some("old")), false, ctx);
                    (running, mrp(act), act.missing_step, act.mrp_allowed())
                },
            )
            .await;
            let ended = if password_error {
                Mrp::earlier(stored(Some("old")), true)
            } else {
                Mrp::allowed(true)
            };
            assert_eq!(
                ((Mrp::allowed(true), 3), ended, 0, true),
                state,
                "password error: {password_error}"
            );
            assert_eq!(Vec::<Seen>::new(), seen, "password error: {password_error}");
        }
    })
    .await;
}

/// Another password while the device connects: the connect goes on. Its password error for
/// the earlier password sets no mark, and MRP joins with the password of the configuration.
#[tokio::test]
async fn a_new_password_during_a_connect_joins_with_it() {
    local(async {
        let (state, seen) = after(
            "new-password-during-connect",
            |act, _| {
                connected_without_mrp(act, Some("old"));
                put(act, At::Connecting);
            },
            |act, ctx| {
                act.update_config(with_password(act, "new"), ctx);
                let connecting = (act.status, act.connects);
                // The connect ends with Companion and a password error of MRP.
                let refusal = act.password_refused(&rejected(), stored(Some("old")), false, ctx);
                let join = act.join_endpoints(Some(both_endpoints()));
                (connecting, refusal, join, mrp(act))
            },
        )
        .await;
        let earlier = Mrp::earlier(stored(Some("old")), false);
        let join = Some(both_endpoints());
        assert_eq!(
            ((DeviceStatus::Connecting, 0), Refusal::Retry, join, earlier),
            state
        );
        assert_eq!(Vec::<Seen>::new(), seen);
    })
    .await;
}

/// A password that is stored while a connect without MRP runs is tried at the end of that
/// connect: another password, and the stored one entered again.
#[tokio::test]
async fn a_password_stored_during_a_connect_without_mrp_is_tried_at_its_end() {
    local(async {
        for same in [false, true] {
            let (state, seen) = after(
                &format!("stored-during-connect-{same}"),
                |act, ctx| {
                    refuse(act, ctx, Some("secret"), &rejected());
                    put(act, At::Connecting);
                },
                move |act, ctx| {
                    let left_out = first_call_airplay(act);
                    if same {
                        act.dispatch(DeviceMsg::PasswordStored, ctx);
                    } else {
                        act.update_config(with_password(act, "other"), ctx);
                    }
                    let stored = mrp(act);
                    // The connect ends with a handle without MRP and without a join.
                    let join = act.join_endpoints(None);
                    act.start_missing(join, ctx);
                    (left_out, stored, mrp(act), act.connects)
                },
            )
            .await;
            assert_eq!(
                (Some(false), Mrp::allowed(false), Mrp::allowed(true), 0),
                state,
                "same: {same}"
            );
            assert_eq!(vec![false], marks(&seen), "same: {same}");
        }
    })
    .await;
}

/// A stored password for a device with MRP open starts nothing: the connection stays, and the
/// next connect uses the password.
#[tokio::test]
async fn a_new_password_with_mrp_open_keeps_the_connection() {
    use ratv::ExposeSecret;
    local(async {
        let (state, seen) = after(
            "new-password-mrp-open",
            |act, _| connected_without_mrp(act, Some("old")),
            |act, ctx| {
                let before = (act.generation, act.connects, act.close_count());
                // As `update_config` does for another password, with MRP open in the handle.
                act.cfg.airplay_password = stored(Some("new"));
                act.try_password(true, ctx);
                let kept = before == (act.generation, act.connects, act.close_count());
                let password = act.client_options().0.airplay_password;
                let password = password.map(|p| p.expose_secret().to_owned());
                (mrp(act), act.status, kept, password)
            },
        )
        .await;
        let password = Some("new".to_owned());
        assert_eq!(
            (Mrp::allowed(false), DeviceStatus::Connected, true, password),
            state
        );
        assert_eq!(Vec::<Seen>::new(), seen);
    })
    .await;
}

/// Another password starts no connect of a device that is not wanted.
#[tokio::test]
async fn a_new_password_starts_no_connect_of_a_device_that_is_not_wanted() {
    local(async {
        let (state, seen) = after(
            "new-password-not-wanted",
            |act, _| {
                connected_without_mrp(act, Some("old"));
                put(act, At::NotConnected);
            },
            |act, ctx| {
                act.update_config(with_password(act, "new"), ctx);
                let connect = act.timers.connect.is_some();
                (mrp(act), act.status, act.want, act.connects, connect)
            },
        )
        .await;
        let disconnected = DeviceStatus::Disconnected;
        assert_eq!((Mrp::allowed(false), disconnected, false, 0, false), state);
        assert_eq!(Vec::<Seen>::new(), seen);
    })
    .await;
}

/// Another password in the wait of a `Disconnect` starts the timer of the tries and no try.
/// When the device is wanted again in the wait, the timer is there, so MRP is tried.
#[tokio::test]
async fn a_new_password_in_the_wait_of_a_disconnect_is_tried_when_wanted_again() {
    local(async {
        let (state, seen) = after(
            "new-password-disconnect-wait",
            |act, ctx| {
                refuse(act, ctx, Some("old"), &rejected());
                put(act, At::DisconnectWait);
            },
            |act, ctx| {
                act.update_config(with_password(act, "new"), ctx);
                let waiting = (mrp(act), act.missing_running, act.want);
                act.want_again(ctx);
                (waiting, mrp(act), act.want, act.mrp_allowed())
            },
        )
        .await;
        let waiting = (Mrp::allowed(true), false, false);
        assert_eq!((waiting, Mrp::allowed(true), true, true), state);
        assert_eq!(vec![false], marks(&seen));
    })
    .await;
}

/// Another password ends the mark of a device that is not connected, and starts nothing.
#[tokio::test]
async fn a_new_password_clears_the_mark_of_a_device_that_is_not_connected() {
    local(async {
        let (state, seen) = after(
            "new-password-not-connected",
            |act, ctx| {
                refuse(act, ctx, Some("old"), &rejected());
                put(act, At::NotConnected);
            },
            |act, ctx| {
                act.update_config(with_password(act, "new"), ctx);
                (mrp(act), act.connects, first_call_airplay(act))
            },
        )
        .await;
        assert_eq!((Mrp::allowed(false), 0, Some(true)), state);
        assert_eq!(vec![false], marks(&seen));
    })
    .await;
}

/// The three password errors, each with the stored password of its connect.
const PASSWORD_ERRORS: [(&str, MakeError, Option<&str>); 3] = [
    ("required", required, None),
    ("rejected", rejected, Some("secret")),
    ("locked", locked, Some("secret")),
];

/// A password error of a try of the missing protocols stops the tries: the timer ends, the
/// password of the try is stored as refused, and a later start of the tries starts none.
#[tokio::test]
async fn a_password_error_stops_the_missing_tries() {
    local(async {
        for (error, make, password) in PASSWORD_ERRORS {
            let (state, _) = after(
                &format!("stops-tries-{error}"),
                move |act, ctx| {
                    connected_without_mrp(act, password);
                    act.start_missing(None, ctx);
                },
                move |act, ctx| {
                    let before = mrp(act);
                    act.missing_failed(&make(), stored(password), false, ctx);
                    let stopped = mrp(act);
                    act.start_missing(None, ctx);
                    (before, stopped, mrp(act))
                },
            )
            .await;
            let marked = Mrp::marked(stored(password));
            assert_eq!(
                (Mrp::allowed(true), marked.clone(), marked),
                state,
                "{error}"
            );
        }
    })
    .await;
}

/// A password error of MRP keeps the connection: the status stays `Connected`, the device
/// stays wanted, and nothing closes.
#[tokio::test]
async fn a_password_error_keeps_the_status_connected() {
    local(async {
        for (error, make, password) in PASSWORD_ERRORS {
            let (state, _) = after(
                &format!("keeps-status-{error}"),
                move |act, _| connected_without_mrp(act, password),
                move |act, ctx| {
                    let counts = |act: &AppleTvActor| {
                        (act.generation, act.close_count(), act.disconnect_count())
                    };
                    let before = counts(act);
                    act.missing_failed(&make(), stored(password), false, ctx);
                    let shown = *act.status_tx.borrow();
                    (act.status, shown, act.want, before == counts(act))
                },
            )
            .await;
            let connected = DeviceStatus::Connected;
            assert_eq!((connected, connected, true, true), state, "{error}");
        }
    })
    .await;
}

/// A password error sends one mark event and no status. The same error again sends nothing.
#[tokio::test]
async fn a_password_error_sends_the_mark_event_and_no_status() {
    local(async {
        for (error, make, password) in PASSWORD_ERRORS {
            let ((), seen) = after(
                &format!("mark-event-{error}"),
                move |act, _| connected_without_mrp(act, password),
                move |act, ctx| {
                    act.missing_failed(&make(), stored(password), false, ctx);
                    act.missing_failed(&make(), stored(password), false, ctx);
                },
            )
            .await;
            assert_eq!(vec![Seen::PasswordNeeded(true)], seen, "{error}");
        }
    })
    .await;
}

/// A disconnect keeps the refused password and the mark: the next connect leaves out MRP.
#[tokio::test]
async fn a_disconnect_keeps_the_mark() {
    local(async {
        let (state, seen) = after(
            "disconnect-keeps-mark",
            |act, ctx| refuse(act, ctx, Some("secret"), &rejected()),
            |act, ctx| {
                act.dispatch(DeviceMsg::Disconnect, ctx);
                // The end of the wait of the disconnect.
                act.disconnect(ctx);
                (mrp(act), act.status, first_call_airplay(act))
            },
        )
        .await;
        let marked = Mrp::marked(stored(Some("secret")));
        assert_eq!((marked, DeviceStatus::Disconnected, Some(false)), state);
        assert_eq!(Vec::<bool>::new(), marks(&seen));
    })
    .await;
}

/// The values that a connect or a try found on the network keep the refused password and the
/// mark: they are not a change of the configuration by the user.
#[tokio::test]
async fn found_values_keep_the_refused_password() {
    local(async {
        let (state, seen) = after(
            "found-values",
            |act, ctx| refuse(act, ctx, Some("secret"), &rejected()),
            |act, _| {
                let mut found = act.cfg.clone();
                found.address = Some("192.0.2.7".parse().expect("ip"));
                found.known_ids.push("UUID-2".into());
                // As the end of a connect and of a try does with a found configuration.
                act.set_config(found);
                let addr = |s: &str| Some(s.parse().expect("address"));
                act.endpoints = Some(Endpoints::new(
                    addr("192.0.2.7:49153"),
                    addr("192.0.2.7:7000"),
                ));
                (mrp(act), first_call_airplay(act))
            },
        )
        .await;
        assert_eq!((Mrp::marked(stored(Some("secret"))), Some(false)), state);
        assert_eq!(Vec::<bool>::new(), marks(&seen));
    })
    .await;
}

/// While the password is refused, a start of the tries of the missing protocols starts none:
/// Companion that is open again in a new handle starts no MRP try.
#[tokio::test]
async fn companion_back_after_a_password_error_starts_no_mrp_try() {
    local(async {
        let (state, seen) = after(
            "companion-back",
            |act, ctx| {
                refuse(act, ctx, Some("secret"), &rejected());
                act.missing_step = 2;
            },
            |act, ctx| {
                act.start_missing(None, ctx);
                (mrp(act), act.missing_running, act.missing_step)
            },
        )
        .await;
        assert_eq!((Mrp::marked(stored(Some("secret"))), false, 2), state);
        assert_eq!(Vec::<Seen>::new(), seen);
    })
    .await;
}

/// While the password is refused, no call of a connect has the AirPlay endpoint. So a slow
/// Companion starts no MRP connect next to it, and no MRP join follows.
#[tokio::test]
async fn a_slow_companion_starts_no_mrp_while_the_password_is_refused() {
    local(async {
        let (state, _) = after(
            "slow-companion-refused",
            |act, ctx| refuse(act, ctx, Some("secret"), &rejected()),
            |act, _| {
                let plan = act.connect_plan();
                let both = both_endpoints();
                let join = act.join_endpoints(Some(both));
                (plan.first_call(), plan.second_call(both, false), join)
            },
        )
        .await;
        let companion = Some(Endpoints::new(both_endpoints().companion, None));
        assert_eq!((companion, companion, None), state);
    })
    .await;
}

/// A command for the remote entity.
fn cursor_up() -> Command {
    command(
        EntityKind::Remote,
        "send_cmd",
        serde_json::json!({ "command": "CURSOR_UP" }),
    )
}

/// A command for a device that is not connected starts a connect without MRP while the
/// password is refused, also for a device without a stored password: the refused value and
/// the mark stay.
#[tokio::test]
async fn a_command_that_starts_a_connect_sends_no_refused_password() {
    local(async {
        for (error, make, password) in PASSWORD_ERRORS {
            let (state, seen) = after(
                &format!("command-connect-{error}"),
                move |act, ctx| {
                    refuse(act, ctx, password, &make());
                    put(act, At::NotConnected);
                },
                |act, ctx| {
                    // Without a connection the command itself fails later.
                    let _ = act.command(cursor_up(), ctx);
                    let state = (mrp(act), first_call_airplay(act), act.connects, act.want);
                    // Stops the connect, so the test does no IO.
                    act.close(ctx);
                    state
                },
            )
            .await;
            let marked = Mrp::marked(stored(password));
            assert_eq!((marked, Some(false), 1, true), state, "{error}");
            assert_eq!(Vec::<bool>::new(), marks(&seen), "{error}");
        }
    })
    .await;
}

/// A command in the wait of a disconnect keeps the connection and starts no MRP try while the
/// password is refused.
#[tokio::test]
async fn a_command_in_the_wait_of_a_disconnect_sends_no_refused_password() {
    local(async {
        for (error, make, password) in PASSWORD_ERRORS {
            let (state, seen) = after(
                &format!("command-wait-{error}"),
                move |act, ctx| {
                    refuse(act, ctx, password, &make());
                    put(act, At::DisconnectWait);
                },
                |act, ctx| {
                    // Without a handle the command itself fails later.
                    let _ = act.command(cursor_up(), ctx);
                    (mrp(act), act.missing_running, act.connects, act.want)
                },
            )
            .await;
            let marked = Mrp::marked(stored(password));
            assert_eq!((marked, false, 0, true), state, "{error}");
            assert_eq!(Vec::<bool>::new(), marks(&seen), "{error}");
        }
    })
    .await;
}

/// A new actor has no refused password: the first connect, which a command starts, has the
/// AirPlay endpoint in its calls.
#[tokio::test]
async fn a_new_actor_has_no_refused_password() {
    local(async {
        let (state, seen) = after(
            "new-actor-password",
            |_, _| {},
            |act, ctx| {
                let new = mrp(act);
                let _ = act.command(cursor_up(), ctx);
                let both = both_endpoints();
                // After a search, and at endpoints that are known.
                let found = act.connect_plan().second_call(both, false);
                act.endpoints = Some(both);
                let state = (new, act.connects, found, first_call_airplay(act));
                // Stops the connect, so the test does no IO.
                act.close(ctx);
                state
            },
        )
        .await;
        let both = Some(both_endpoints());
        assert_eq!((Mrp::allowed(false), 1, both, Some(true)), state);
        assert_eq!(Vec::<bool>::new(), marks(&seen));
    })
    .await;
}

/// A change of another option while a try runs does not allow the password again: the try
/// ends with a password error for the password that the configuration still has, so the
/// device is marked and no new try starts.
#[tokio::test]
async fn another_option_during_a_try_sends_no_refused_password() {
    local(async {
        let (state, seen) = after(
            "option-during-try",
            |act, ctx| {
                connected_without_mrp(act, Some("secret"));
                act.missing_running = true;
                act.schedule_missing(ctx);
            },
            |act, ctx| {
                let version = act.cfg_version;
                let cfg = DeviceConfig {
                    global_volume: !act.cfg.global_volume,
                    ..act.cfg.clone()
                };
                act.update_config(cfg, ctx);
                let changed = act.cfg_version != version;
                // The try ends.
                act.missing_running = false;
                act.missing_failed(&rejected(), stored(Some("secret")), false, ctx);
                (changed, mrp(act), act.mrp_allowed())
            },
        )
        .await;
        assert_eq!((true, Mrp::marked(stored(Some("secret"))), false), state);
        assert_eq!(vec![true], marks(&seen));
    })
    .await;
}

/// A pairing error is not a password error, and a password error is not a pairing error. A
/// pairing error of a try stops the tries and refuses no password: the device gets no mark,
/// and MRP stays allowed.
#[tokio::test]
async fn a_pairing_error_is_not_a_password_error() {
    use crate::device::{pairing_not_valid, password_error};
    let pairing = || {
        ratv::Error::Hap(ratv_hap::Error::Device(
            ratv_hap::DeviceError::Authentication,
        ))
    };
    assert!(pairing_not_valid(&pairing()));
    assert!(!password_error(&pairing()));
    assert!(!password_error(&ratv::Error::NoEndpoints));
    for (error, make, _) in PASSWORD_ERRORS {
        assert!(password_error(&make()), "{error}");
        assert!(!pairing_not_valid(&make()), "{error}");
    }
    local(async {
        let (state, seen) = after(
            "pairing-error",
            |act, ctx| {
                connected_without_mrp(act, Some("secret"));
                act.start_missing(None, ctx);
            },
            move |act, ctx| {
                act.missing_failed(&pairing(), stored(Some("secret")), false, ctx);
                (mrp(act), act.mrp_allowed(), first_call_airplay(act))
            },
        )
        .await;
        assert_eq!((Mrp::allowed(false), true, Some(true)), state);
        assert_eq!(Vec::<bool>::new(), marks(&seen));
    })
    .await;
}

/// The states after `msg` for a connected device whose Apple TV refused the access, in the
/// state `at`: after the message, with [`first_call_airplay`] and `want`; when the tries run,
/// which for a connect is at its end; and after the next try ended with the same refusal. Also
/// returns the access events of all of it.
async fn ask_after_an_access_refusal(
    name: &str,
    at: At,
    msg: DeviceMsg,
) -> (((Access, Option<bool>, bool), Access, Access), Vec<bool>) {
    let (state, seen) = after(
        name,
        move |act, ctx| {
            deny(act, ctx, None);
            put(act, at);
        },
        move |act, ctx| {
            act.dispatch(msg, ctx);
            let asked = (access(act), first_call_airplay(act), act.want);
            if matches!(at, At::NotConnected | At::Connecting) {
                // The connect ends with a handle without MRP, and the tries start.
                end_connect(act, ctx);
                act.start_missing(None, ctx);
            }
            let tried = access(act);
            act.missing_failed(&access_denied(), None, false, ctx);
            let stopped = access(act);
            // Stops what the message started, so the test does no IO.
            act.close(ctx);
            (asked, tried, stopped)
        },
    )
    .await;
    (state, access_marks(&seen))
}

/// A Remote that asks for a device tries MRP again after an access refusal. The mark stays
/// during the try, and the same refusal stops the tries again without a second mark event.
#[tokio::test]
async fn a_remote_that_asks_tries_mrp_after_an_access_refusal() {
    local(async {
        for at in At::ALL {
            let name = format!("ask-access-{at:?}");
            let (state, events) = ask_after_an_access_refusal(&name, at, DeviceMsg::Connect).await;
            // A connection tries at once. A connect has the AirPlay endpoint, or gets the try
            // at its end.
            let at_once = matches!(at, At::Connected | At::DisconnectWait);
            let asked = (Access::tried(at_once), Some(true), true);
            assert_eq!(
                (asked, Access::tried(true), Access::MARKED),
                state,
                "{name}"
            );
            assert_eq!(Vec::<bool>::new(), events, "{name}: the mark stays");
        }
        // A command that finds the end of a standby counts as a Remote that asks.
        for at in [At::Connected, At::DisconnectWait] {
            let name = format!("standby-end-access-{at:?}");
            let (state, events) =
                ask_after_an_access_refusal(&name, at, DeviceMsg::StandbyEnded).await;
            let asked = (Access::tried(true), Some(true), true);
            assert_eq!(
                (asked, Access::tried(true), Access::MARKED),
                state,
                "{name}"
            );
            assert_eq!(Vec::<bool>::new(), events, "{name}: the mark stays");
        }
    })
    .await;
}

/// A disconnect keeps the access refusal and the mark: no mark event goes out.
#[tokio::test]
async fn a_disconnect_keeps_the_access_mark() {
    local(async {
        let (state, seen) = after(
            "disconnect-keeps-access-mark",
            |act, ctx| deny(act, ctx, None),
            |act, ctx| {
                act.dispatch(DeviceMsg::Disconnect, ctx);
                // The end of the wait of the disconnect.
                act.disconnect(ctx);
                (access(act), act.status)
            },
        )
        .await;
        assert_eq!((Access::MARKED, DeviceStatus::Disconnected), state);
        assert_eq!(Vec::<bool>::new(), access_marks(&seen));
    })
    .await;
}

/// Another pairing or address ends the access refusal and the mark, also of a device that is
/// not wanted.
#[tokio::test]
async fn a_new_target_ends_the_access_mark() {
    local(async {
        for pairing in [true, false] {
            for at in [At::Connected, At::DisconnectWait, At::NotConnected] {
                let name = format!("new-target-access-mark-{pairing}-{at:?}");
                let (state, seen) = after(
                    &name,
                    move |act, ctx| {
                        deny(act, ctx, None);
                        put(act, at);
                    },
                    move |act, ctx| {
                        act.update_config(other_target(act, pairing), ctx);
                        let state = (access(act), act.connects);
                        act.close(ctx);
                        state
                    },
                )
                .await;
                // Only a wanted device connects again.
                let connects = u64::from(matches!(at, At::Connected));
                assert_eq!((Access::allowed(false), connects), state, "{name}");
                assert_eq!(vec![false], access_marks(&seen), "{name}");
            }
        }
    })
    .await;
}

/// A password error of an MRP connect ends the access mark: when the device is marked for the
/// password, and when the configuration has another password since the try started.
#[tokio::test]
async fn a_password_error_ends_the_access_mark() {
    local(async {
        // The Apple TV asks for a password that the device does not have.
        let (state, seen) = after(
            "password-error-access-mark",
            |act, ctx| deny(act, ctx, None),
            |act, ctx| {
                // A Remote asks: MRP is tried again.
                act.dispatch(DeviceMsg::Connect, ctx);
                act.missing_failed(&required(), None, false, ctx);
                (access(act), mrp(act))
            },
        )
        .await;
        assert_eq!((Access::allowed(false), Mrp::marked(None)), state);
        assert_eq!(
            vec![Seen::AccessDenied(false), Seen::PasswordNeeded(true)],
            seen
        );

        // The try started with a password, and the configuration has another one at its end.
        let (state, seen) = after(
            "earlier-password-error-access-mark",
            |act, ctx| deny(act, ctx, Some("old")),
            |act, ctx| {
                act.dispatch(DeviceMsg::Connect, ctx);
                act.update_config(with_password(act, "new"), ctx);
                act.missing_failed(&rejected(), stored(Some("old")), false, ctx);
                (access(act), mrp(act))
            },
        )
        .await;
        let earlier = Mrp::earlier(stored(Some("old")), true);
        assert_eq!((Access::allowed(true), earlier), state);
        assert_eq!(vec![Seen::AccessDenied(false)], seen);
    })
    .await;
}

/// A stored AirPlay password starts an MRP try on a connected device after an access refusal:
/// the stored password entered again, and another password. The mark stays, and the same
/// refusal stops the tries again.
#[tokio::test]
async fn a_stored_password_tries_mrp_after_an_access_refusal() {
    local(async {
        for same in [true, false] {
            let (state, seen) = after(
                &format!("stored-password-access-{same}"),
                |act, ctx| {
                    deny(act, ctx, Some("secret"));
                    act.missing_step = 4;
                },
                move |act, ctx| {
                    if same {
                        act.dispatch(DeviceMsg::PasswordStored, ctx);
                    } else {
                        act.update_config(with_password(act, "other"), ctx);
                    }
                    let tried = (access(act), act.missing_step, act.mrp_allowed());
                    let used = act.cfg.airplay_password.clone();
                    act.missing_failed(&access_denied(), used, false, ctx);
                    (tried, access(act))
                },
            )
            .await;
            let tried = (Access::tried(true), 0, true);
            assert_eq!((tried, Access::MARKED), state, "same: {same}");
            assert_eq!(Vec::<Seen>::new(), seen, "same: {same}");
        }
    })
    .await;
}

/// A try that started with an earlier password ends with an access refusal: the next try starts
/// at once with the password of the configuration. Its refusal stops the tries and marks the
/// device.
#[tokio::test]
async fn a_refusal_of_a_try_with_an_earlier_password_starts_one_more_try() {
    local(async {
        let (state, seen) = after(
            "access-refusal-earlier-password",
            |act, ctx| {
                connected_without_mrp(act, Some("old"));
                act.missing_step = 3;
                act.schedule_missing(ctx);
            },
            |act, ctx| {
                act.update_config(with_password(act, "new"), ctx);
                act.missing_failed(&access_denied(), stored(Some("old")), false, ctx);
                let next = (access(act), act.missing_step, act.mrp_allowed());
                act.missing_failed(&access_denied(), stored(Some("new")), false, ctx);
                (next, access(act), act.mrp_allowed())
            },
        )
        .await;
        let next = (Access::allowed(true), 0, true);
        assert_eq!((next, Access::MARKED, false), state);
        assert_eq!(vec![Seen::AccessDenied(true)], seen);
    })
    .await;
}

/// An access refusal keeps the mark of a needed AirPlay password: a device without a stored
/// password can have both marks.
#[tokio::test]
async fn an_access_refusal_keeps_the_password_mark() {
    local(async {
        let (state, seen) = after(
            "access-refusal-password-mark",
            |act, ctx| refuse(act, ctx, None, &required()),
            |act, ctx| {
                // A Remote asks: MRP is tried again without a password.
                act.dispatch(DeviceMsg::Connect, ctx);
                act.missing_failed(&access_denied(), None, false, ctx);
                (mrp(act), access(act))
            },
        )
        .await;
        let password = Mrp::allowed(false).still_marked();
        assert_eq!((password, Access::MARKED), state);
        assert_eq!(vec![Seen::AccessDenied(true)], seen);
    })
    .await;
}

/// Another error than an access refusal keeps the tries of the missing protocols: a timeout of
/// a try stops nothing and marks nothing.
#[tokio::test]
async fn another_error_keeps_the_tries() {
    local(async {
        let (state, seen) = after(
            "access-other-error",
            |act, ctx| {
                connected_without_mrp(act, None);
                act.start_missing(None, ctx);
            },
            |act, ctx| {
                act.missing_failed(&ratv::Error::Timeout, None, false, ctx);
                (access(act), mrp(act), act.mrp_allowed())
            },
        )
        .await;
        assert_eq!((Access::allowed(true), Mrp::allowed(true), true), state);
        assert_eq!(Vec::<Seen>::new(), seen);
    })
    .await;
}
