// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! The command handlers of the entities of one Apple TV: each one checks a command of the library
//! and sends it to the device actor.
//!
//! A handler never waits for the end of a run or for a connect: the actor answers a command when
//! it accepted it. A command that the Remote may send again, because the Apple TV was not
//! connected, the time was over or too many commands wait, is answered OK, see
//! [`ServiceError::answers_ok`]. A command that the Apple TV has no command for is answered OK
//! too, see [`Refusal::NoCommand`]. Other errors are answered with their [`CommandError`] and
//! logged.
//!
//! A command can be the first to find that a standby of the Remote ended before the link saw it,
//! for example the press that woke the Remote. Its handler then sends `StandbyEnded` to the actor
//! before the command, see [`ReleaseGate`]: the actor ends the runs that send at that message,
//! and the command comes after it.

use crate::device::{Browse, Command, DeviceAddr, HoldCommand, Request, Search};
use crate::driver::link::send_standby_ended;
use crate::driver::release_gate::ReleaseGate;
use crate::entities::command::EntityCommand;
use crate::entities::remote::PressAndHold;
use crate::entities::{Parsed, Refusal, SelectKind, media_player, remote};
use crate::errors::ServiceError;
use crate::logging::RemoteText;
use futures::future::Either;
use log::{Level, debug, log};
use std::borrow::Cow;
use std::fmt;
use ucr_integration::entity::{
    CommandError, CommandHandler, EntityHandle, EntityKind as LibKind, MediaPlayer,
    MediaPlayerCommand, Remote, RemoteCommand, Select, SelectCommand,
};
use ucr_integration::media::{
    BrowseRequest, BrowseResult, MediaBrowser, SearchRequest, SearchResult,
};

/// The command handler and media browser of the media player entity.
pub struct MediaPlayerHandler {
    pub actor: DeviceAddr,
    /// The release gate of the device, see [`send_parsed`].
    pub gate: ReleaseGate,
    /// For the log of a browse or search error.
    pub entity_id: String,
    /// The entity has the press-and-hold feature: the hold and the release of the library go to
    /// the device actor. Without it the library does not send them.
    pub press_and_hold: bool,
}

impl CommandHandler<MediaPlayer> for MediaPlayerHandler {
    fn command(
        &self,
        entity: &EntityHandle<MediaPlayer>,
        command: MediaPlayerCommand,
    ) -> impl Future<Output = Result<(), CommandError>> + Send {
        let command = if self.press_and_hold {
            match media_player::parse_held(command) {
                Ok(parsed) => {
                    return Either::Left(send_held(&self.actor, &self.gate, entity, parsed));
                }
                Err(command) => command,
            }
        } else {
            command
        };
        Either::Right(send(
            &self.actor,
            &self.gate,
            entity,
            EntityCommand::MediaPlayer(command),
        ))
    }
}

impl MediaBrowser for MediaPlayerHandler {
    fn browse(
        &self,
        request: BrowseRequest,
    ) -> impl Future<Output = Result<BrowseResult, CommandError>> + Send {
        let browse = Browse {
            media_id: request.media_id,
            paging: request.paging,
        };
        // The library runs each browse on a task of its own: no order with the commands.
        let answer = self.actor.send(browse);
        async move {
            answer
                .await
                .unwrap_or_else(|e| Err(ServiceError::from_device_stopped(e)))
                .map_err(|e| {
                    log!(
                        error_level(&e),
                        "browse for {} not done: {e}",
                        self.entity_id
                    );
                    CommandError::from(e)
                })
        }
    }

    /// The search of Apple Music. The log line of an error has no search text.
    fn search(
        &self,
        request: SearchRequest,
    ) -> impl Future<Output = Result<SearchResult, CommandError>> + Send {
        let search = Search {
            query: request.query,
            media_id: request.media_id,
            media_classes: request.media_classes,
            paging: request.paging,
        };
        // As a browse: no order with the commands.
        let answer = self.actor.send(search);
        async move {
            answer
                .await
                .unwrap_or_else(|e| Err(ServiceError::from_device_stopped(e)))
                .map_err(|e| {
                    log!(
                        error_level(&e),
                        "search for {} not done: {e}",
                        self.entity_id
                    );
                    CommandError::from(e)
                })
        }
    }
}

/// The command handler of the remote entity.
pub struct RemoteHandler {
    pub actor: DeviceAddr,
    /// The release gate of the device, see [`send_parsed`].
    pub gate: ReleaseGate,
    /// The entity has the press-and-hold feature: the hold, release and stop commands of the
    /// library go to the device actor. Without it they are not supported (501).
    pub press_and_hold: bool,
}

impl CommandHandler<Remote> for RemoteHandler {
    fn command(
        &self,
        entity: &EntityHandle<Remote>,
        command: RemoteCommand,
    ) -> impl Future<Output = Result<(), CommandError>> + Send {
        let command = if self.press_and_hold {
            match remote::parse_held(command) {
                Ok(parsed) => {
                    return Either::Left(send_held(&self.actor, &self.gate, entity, parsed));
                }
                Err(command) => command,
            }
        } else {
            command
        };
        Either::Right(send(
            &self.actor,
            &self.gate,
            entity,
            EntityCommand::Remote(command),
        ))
    }
}

/// The command handler of one select entity.
pub struct SelectHandler {
    pub actor: DeviceAddr,
    /// The release gate of the device, see [`send_parsed`].
    pub gate: ReleaseGate,
    pub kind: SelectKind,
}

impl CommandHandler<Select> for SelectHandler {
    fn command(
        &self,
        entity: &EntityHandle<Select>,
        command: SelectCommand,
    ) -> impl Future<Output = Result<(), CommandError>> + Send {
        send(
            &self.actor,
            &self.gate,
            entity,
            EntityCommand::Select(self.kind, command),
        )
    }
}

/// Parse `command`, send it to the actor and return its answer. A refused command is not sent.
/// The command is queued before the returned future runs.
fn send<K: LibKind>(
    actor: &DeviceAddr,
    gate: &ReleaseGate,
    entity: &EntityHandle<K>,
    command: EntityCommand,
) -> impl Future<Output = Result<(), CommandError>> + Send + use<K> {
    let kind = command.kind();
    let parsed = command
        .parse()
        .map(|(name, run)| (name, Command { kind, name, run }));
    send_parsed(actor, gate, entity, parsed)
}

/// Send a parsed press-and-hold command to the actor and return its answer, see
/// [`send_parsed`].
fn send_held<K: LibKind>(
    actor: &DeviceAddr,
    gate: &ReleaseGate,
    entity: &EntityHandle<K>,
    parsed: Parsed<PressAndHold>,
) -> impl Future<Output = Result<(), CommandError>> + Send + use<K> {
    let parsed = parsed.map(|(name, command)| (name, HoldCommand { name, command }));
    send_parsed(actor, gate, entity, parsed)
}

/// Send the message of a parsed command to the actor and return its answer. A refused command
/// is not sent: it is answered with its error, or OK with a debug line in the log when the Apple
/// TV has no command for it. The message is queued before the returned future runs.
///
/// When `gate` has a release of a device that is wanted now, the standby ended before the link
/// saw it: [`DeviceMsg::StandbyEnded`] is queued first. The gate stays locked until the message
/// is queued, so the link cannot send its `StandbyEnded` after the message. A refused command
/// does not look at the gate.
///
/// [`DeviceMsg::StandbyEnded`]: crate::device::DeviceMsg::StandbyEnded
fn send_parsed<K: LibKind, M: Request<Reply = Result<(), ServiceError>>>(
    actor: &DeviceAddr,
    gate: &ReleaseGate,
    entity: &EntityHandle<K>,
    parsed: Parsed<M>,
) -> impl Future<Output = Result<(), CommandError>> + Send + use<K, M> {
    let (name, sent) = match parsed {
        Ok((name, msg)) => {
            let mut locked = gate.lock();
            send_standby_ended(&mut locked, actor);
            let answer = actor.send(msg);
            drop(locked);
            (Cow::Borrowed(name), Ok(answer))
        }
        Err((name, refusal)) => (name, Err(refusal)),
    };
    // For the log. A clone of the handle does not allocate.
    let entity = entity.clone();
    async move {
        let result = match sent {
            Ok(answer) => answer
                .await
                .unwrap_or_else(|e| Err(ServiceError::from_device_stopped(e))),
            Err(Refusal::Error(e)) => Err(e),
            Err(no_command @ Refusal::NoCommand(_)) => {
                debug!(
                    "{} for {} ignored: {no_command}",
                    LogName(&name),
                    entity.id()
                );
                return Ok(());
            }
        };
        answer(&LogName(&name), entity.id(), result)
    }
}

/// The name of a command for a log line: a command id as it is. An owned name is text from the
/// Remote and is written as a [`RemoteText`].
struct LogName<'a>(&'a Cow<'static, str>);

impl fmt::Display for LogName<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Cow::Borrowed(id) => f.write_str(id),
            Cow::Owned(text) => RemoteText(text).fmt(f),
        }
    }
}

/// The answer to the Remote for `result`. An error that [`ServiceError::answers_ok`] is
/// answered OK and logged: the device actor logs the command for [`ServiceError::NotConnected`]
/// (at info level) and [`ServiceError::TooManyWaiting`] (as a warning), so this log is at debug
/// level for them. Other errors are logged at the level of [`error_level`].
fn answer(
    name: &LogName<'_>,
    entity_id: &str,
    result: Result<(), ServiceError>,
) -> Result<(), CommandError> {
    match result {
        Ok(()) => Ok(()),
        Err(e) if e.answers_ok() => {
            let level = if matches!(e, ServiceError::NotConnected | ServiceError::TooManyWaiting) {
                Level::Debug
            } else {
                Level::Warn
            };
            log!(
                level,
                "{name} for {entity_id} not done, the answer is OK: {e}"
            );
            Ok(())
        }
        Err(e) => {
            log!(error_level(&e), "{name} for {entity_id} not done: {e}");
            Err(e.into())
        }
    }
}

/// The log level of an error that the Remote gets, see [`ServiceError::is_refusal`].
const fn error_level(e: &ServiceError) -> Level {
    if e.is_refusal() {
        Level::Info
    } else {
        Level::Warn
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config_store::tests::device;
    use crate::device::{
        DEVICE_STOPPED, DeviceMsg, MAX_WAITING, connecting_actor, local, waiting_commands,
    };
    use crate::entities::media_player::{Action, MediaFeatures, SelectOp};
    use crate::entities::remote::RemoteRun;
    use crate::entities::{EntityKind, select};
    use crate::test_support::{AT_ONCE, TestDriver, WAIT_LIMIT, keep_logs, subscribe, take_logs};
    use ratv::mrp::{RepeatMode, ShuffleMode};
    use serde_json::{Value, json};
    use std::time::{Duration, Instant};
    use tokio::sync::mpsc;
    use ucr_integration::media::MediaItem;
    use ucr_integration::{DeviceConnection, DeviceHandle};
    use ucr_integration_testing::TestRemote;

    /// Own limit: longest time for the answer of a command that wakes the Remote while its device
    /// is not connected. It must stay under the default connect wait of the library, 1.5 s.
    const NO_CONNECT_WAIT_LIMIT: Duration = Duration::from_secs(1);

    /// A driver with the media player, the remote and the repeat select of the test device, with
    /// handlers that send to `actor`, and a Remote. The entities have no press-and-hold.
    async fn driver(actor: DeviceAddr) -> (TestDriver, TestRemote) {
        driver_with(actor, false).await
    }

    /// [`driver`], with a media player and a remote entity that have press-and-hold if
    /// `press_and_hold` is set.
    async fn driver_with(actor: DeviceAddr, press_and_hold: bool) -> (TestDriver, TestRemote) {
        let (driver, _device, remote) =
            driver_and_device(actor, press_and_hold, MediaFeatures::ALL).await;
        (driver, remote)
    }

    /// [`driver_with`], with a media player that lists `features`, and the device of the
    /// entities in the library.
    async fn driver_and_device(
        actor: DeviceAddr,
        press_and_hold: bool,
        features: MediaFeatures,
    ) -> (TestDriver, DeviceHandle, TestRemote) {
        let driver = TestDriver::start().await;
        let cfg = device();
        let device = driver
            .handle()
            .add_device(cfg.key.clone())
            .await
            .expect("add the device");
        let gate = ReleaseGate::new(&device);
        device
            .add_media_player(
                media_player::entity(&cfg, press_and_hold, features),
                MediaPlayerHandler {
                    actor: actor.clone(),
                    gate: gate.clone(),
                    entity_id: EntityKind::MediaPlayer.entity_id(&cfg.key),
                    press_and_hold,
                },
            )
            .await
            .expect("media player");
        device
            .add_entity(
                remote::entity(&cfg, press_and_hold),
                RemoteHandler {
                    actor: actor.clone(),
                    gate: gate.clone(),
                    press_and_hold,
                },
            )
            .await
            .expect("remote");
        let kind = SelectKind::Repeat;
        device
            .add_entity(
                select::entity(&cfg, kind),
                SelectHandler { actor, gate, kind },
            )
            .await
            .expect("select");
        let remote = driver.remote().await;
        (driver, device, remote)
    }

    fn id(kind: EntityKind) -> String {
        kind.entity_id(&device().key)
    }

    /// Sends an entity command and returns the answer.
    async fn command(
        remote: &mut TestRemote,
        kind: EntityKind,
        cmd_id: &str,
        params: Value,
    ) -> Value {
        let data = json!({ "entity_id": id(kind), "cmd_id": cmd_id, "params": params });
        remote
            .request("entity_command", Some(data))
            .await
            .expect("an answer")
    }

    /// The next message of the handlers to the actor.
    async fn next(actor: &mut mpsc::UnboundedReceiver<DeviceMsg>) -> DeviceMsg {
        tokio::time::timeout(WAIT_LIMIT, actor.recv())
            .await
            .expect("a message in time")
            .expect("the handlers keep the address")
    }

    /// Reads the next command, answers it with `result` and returns it.
    async fn answer_next(
        actor: &mut mpsc::UnboundedReceiver<DeviceMsg>,
        result: Result<(), ServiceError>,
    ) -> Command {
        match next(actor).await {
            DeviceMsg::Command(cmd, reply) => {
                let _ = reply.send(result);
                cmd
            }
            _ => panic!("a command with an answer channel"),
        }
    }

    async fn stop(driver: TestDriver, remote: TestRemote) {
        remote.close().await;
        driver.stop().await.expect("a clean stop");
    }

    /// A command of each kind reaches the actor with its log name and its checked operation.
    /// The answer comes as soon as the actor accepted it: a long remote run does not hold the
    /// next command, which the actor gets in order. The actor ends the run at the next command,
    /// see `new_command_ends_a_sequence_and_runs` of the actor.
    #[tokio::test]
    async fn a_command_reaches_the_actor_and_the_next_one_too() {
        let (tx, mut actor) = mpsc::unbounded_channel();
        let (driver, mut remote) = driver(DeviceAddr::new(tx)).await;

        let long = json!({ "command": "CURSOR_UP", "repeat": 20, "delay": 5000 });
        let (answer, cmd) = tokio::join!(
            command(&mut remote, EntityKind::Remote, "send_cmd", long),
            answer_next(&mut actor, Ok(()))
        );
        assert_eq!(200, answer["code"], "{answer}");
        assert_eq!((EntityKind::Remote, "send_cmd"), (cmd.kind, cmd.name));
        let RemoteRun { repeat, delay, .. } = cmd.run;
        assert_eq!((20, Duration::from_secs(5)), (repeat, delay));

        let (answer, cmd) = tokio::join!(
            command(
                &mut remote,
                EntityKind::MediaPlayer,
                "play_pause",
                json!({})
            ),
            answer_next(&mut actor, Ok(()))
        );
        assert_eq!(200, answer["code"], "{answer}");
        assert_eq!(
            (EntityKind::MediaPlayer, "play_pause"),
            (cmd.kind, cmd.name)
        );
        assert_eq!(RemoteRun::once(Action::PlayPause), cmd.run);

        let select = EntityKind::Select(SelectKind::Repeat);
        let (answer, cmd) = tokio::join!(
            command(&mut remote, select, "select_next", json!({})),
            answer_next(&mut actor, Ok(()))
        );
        assert_eq!(200, answer["code"], "{answer}");
        assert_eq!((select, "select_next"), (cmd.kind, cmd.name));
        let next = SelectOp::Next { cycle: true };
        assert_eq!(
            RemoteRun::once(Action::Select(SelectKind::Repeat, next)),
            cmd.run
        );
        assert!(actor.try_recv().is_err());
        stop(driver, remote).await;
    }

    /// A message that the actor got from the handlers.
    #[derive(Debug, Clone, PartialEq)]
    enum Got {
        /// A press-and-hold command, with its log name.
        Held(&'static str, PressAndHold),
        Command(RemoteRun),
    }

    /// Answers a command for the actor OK and adds it to `got`.
    fn serve(msg: DeviceMsg, got: &mut Vec<Got>) {
        match msg {
            DeviceMsg::Hold(cmd, reply) => {
                let _ = reply.send(Ok(()));
                got.push(Got::Held(cmd.name, cmd.command));
            }
            DeviceMsg::Command(cmd, reply) => {
                let _ = reply.send(Ok(()));
                got.push(Got::Command(cmd.run));
            }
            _ => panic!("a command"),
        }
    }

    /// Runs `request` and answers the commands that the actor gets until its answer comes.
    async fn served(
        actor: &mut mpsc::UnboundedReceiver<DeviceMsg>,
        got: &mut Vec<Got>,
        request: impl Future<Output = Value>,
    ) -> Value {
        let mut request = std::pin::pin!(request);
        loop {
            tokio::select! {
                answer = &mut request => return answer,
                Some(msg) = actor.recv() => serve(msg, got),
            }
        }
    }

    /// Answers the commands that the actor gets until it got `last`.
    async fn served_until(
        actor: &mut mpsc::UnboundedReceiver<DeviceMsg>,
        got: &mut Vec<Got>,
        last: &Got,
    ) {
        while got.last() != Some(last) {
            serve(next(actor).await, got);
        }
    }

    /// The request of a held button, as the Remote sends it.
    fn held(command: &str) -> Value {
        json!({ "command": command, "repeat": 4, "press": true })
    }

    /// Without press-and-hold, the request of a held button is a tap, and `stop_send` is not
    /// supported and does not reach the actor, for the remote entity and for the media player.
    #[tokio::test]
    async fn without_press_and_hold_a_held_button_is_a_tap() {
        let (tx, mut actor) = mpsc::unbounded_channel();
        let (driver, mut remote) = driver(DeviceAddr::new(tx)).await;
        for _ in 0..2 {
            let request = command(
                &mut remote,
                EntityKind::Remote,
                "send_cmd",
                held("VOLUME_UP"),
            );
            let (answer, cmd) = tokio::join!(request, answer_next(&mut actor, Ok(())));
            assert_eq!(200, answer["code"], "{answer}");
            assert_eq!((EntityKind::Remote, "send_cmd"), (cmd.kind, cmd.name));
            assert_eq!(RemoteRun::once(Action::VolumeUp), cmd.run);
        }
        let answer = command(&mut remote, EntityKind::Remote, "stop_send", json!({})).await;
        assert_eq!(501, answer["code"], "{answer}");
        let text = "Unknown command: stop_send";
        assert!(answer.to_string().contains(text), "{answer}");

        let player = EntityKind::MediaPlayer;
        for _ in 0..2 {
            let request = command(&mut remote, player, "volume_up", pressed());
            let (answer, cmd) = tokio::join!(request, answer_next(&mut actor, Ok(())));
            assert_eq!(200, answer["code"], "{answer}");
            assert_eq!((player, "volume_up"), (cmd.kind, cmd.name));
            assert_eq!(RemoteRun::once(Action::VolumeUp), cmd.run);
        }
        let held = json!({ "command": "volume_up" });
        let answer = command(&mut remote, player, "stop_send", held).await;
        assert_eq!(501, answer["code"], "{answer}");
        assert!(actor.try_recv().is_err());
        stop(driver, remote).await;
    }

    /// With press-and-hold, a held button reaches the actor as one hold and one release, a
    /// `stop_send` while nothing is held as a stop, and a tap as a command.
    ///
    /// The library ends a hold itself 500 ms after the last request of the button. The actor
    /// then got the release before the `stop_send`, which is a stop: the test takes both
    /// orders.
    #[tokio::test]
    async fn press_and_hold_commands_go_to_the_actor() {
        let (tx, mut actor) = mpsc::unbounded_channel();
        let (driver, mut remote) = driver_with(DeviceAddr::new(tx), true).await;
        let kind = EntityKind::Remote;
        let mut got = Vec::new();
        let hold = Got::Held("send_cmd", PressAndHold::Hold(Action::VolumeUp));
        let release = Got::Held("stop_send", PressAndHold::Release);
        let stop_send = Got::Held("stop_send", PressAndHold::Stop);

        let request = command(&mut remote, kind, "send_cmd", held("VOLUME_UP"));
        let answer = served(&mut actor, &mut got, request).await;
        assert_eq!(200, answer["code"], "{answer}");
        let request = command(&mut remote, kind, "stop_send", json!({}));
        let answer = served(&mut actor, &mut got, request).await;
        assert_eq!(200, answer["code"], "{answer}");
        // The release comes after the answer of the `stop_send` that ends the hold.
        if got.len() < 2 {
            served_until(&mut actor, &mut got, &release).await;
        }
        assert_eq!([&hold, &release], [&got[0], &got[1]], "{got:?}");
        // Only when the library ended the hold: the `stop_send` was a stop.
        assert!(got[2..].iter().all(|g| *g == stop_send), "{got:?}");

        // Nothing is held now.
        got.clear();
        let request = command(&mut remote, kind, "stop_send", json!({}));
        let answer = served(&mut actor, &mut got, request).await;
        assert_eq!(200, answer["code"], "{answer}");
        assert_eq!(vec![stop_send], got);

        got.clear();
        let tap = json!({ "command": "VOLUME_UP" });
        let request = command(&mut remote, kind, "send_cmd", tap);
        let answer = served(&mut actor, &mut got, request).await;
        assert_eq!(200, answer["code"], "{answer}");
        assert_eq!(vec![Got::Command(RemoteRun::once(Action::VolumeUp))], got);
        assert!(actor.try_recv().is_err());
        stop(driver, remote).await;
    }

    /// A hold of an unknown command is refused as its tap and does not reach the actor. The
    /// release that the library sends for it does: at the `stop_send`, or before it when the
    /// library ended the hold itself.
    #[tokio::test]
    async fn a_refused_hold_is_not_sent_and_its_release_is() {
        let (tx, mut actor) = mpsc::unbounded_channel();
        let (driver, mut remote) = driver_with(DeviceAddr::new(tx), true).await;
        let kind = EntityKind::Remote;
        let mut got = Vec::new();
        let release = Got::Held("stop_send", PressAndHold::Release);
        let stop_send = Got::Held("stop_send", PressAndHold::Stop);

        let tap = json!({ "command": "NOT_OURS" });
        let request = command(&mut remote, kind, "send_cmd", tap);
        let tap = served(&mut actor, &mut got, request).await;
        let request = command(&mut remote, kind, "send_cmd", held("NOT_OURS"));
        let hold = served(&mut actor, &mut got, request).await;
        assert_eq!(501, hold["code"], "{hold}");
        assert_eq!(tap["msg_data"], hold["msg_data"]);
        let request = command(&mut remote, kind, "stop_send", json!({}));
        let answer = served(&mut actor, &mut got, request).await;
        assert_eq!(200, answer["code"], "{answer}");
        if got.is_empty() {
            served_until(&mut actor, &mut got, &release).await;
        }
        assert_eq!(release, got[0], "{got:?}");
        // Only when the library ended the hold: the `stop_send` was a stop.
        assert!(got[1..].iter().all(|g| *g == stop_send), "{got:?}");
        stop(driver, remote).await;
    }

    /// The parameters of a held button of the media player, as the Remote sends them.
    fn pressed() -> Value {
        json!({ "press": true })
    }

    /// With press-and-hold, a held button of the media player reaches the actor as one hold,
    /// with the name and the action of its tap, and one release. A `stop_send` while nothing is
    /// held is answered OK by the library, and the actor gets nothing.
    ///
    /// The library ends a hold itself 500 ms after the last request of the button: the actor
    /// then got the release before the `stop_send`.
    #[tokio::test]
    async fn media_player_holds_go_to_the_actor() {
        let (tx, mut actor) = mpsc::unbounded_channel();
        let (driver, mut remote) = driver_with(DeviceAddr::new(tx), true).await;
        let kind = EntityKind::MediaPlayer;
        let release = Got::Held("stop_send", PressAndHold::Release);
        for (cmd_id, action) in [
            ("cursor_down", Action::Press(ratv::Key::Down)),
            ("FAST_FORWARD_BEGIN", Action::FastForwardBegin),
        ] {
            let mut got = Vec::new();
            let hold = Got::Held(cmd_id, PressAndHold::Hold(action));
            let request = command(&mut remote, kind, cmd_id, pressed());
            let answer = served(&mut actor, &mut got, request).await;
            assert_eq!(200, answer["code"], "{cmd_id}: {answer}");
            let params = json!({ "command": cmd_id });
            let request = command(&mut remote, kind, "stop_send", params.clone());
            let answer = served(&mut actor, &mut got, request).await;
            assert_eq!(200, answer["code"], "{cmd_id}: {answer}");
            // The release comes after the answer of the `stop_send` that ends the hold.
            if got.len() < 2 {
                served_until(&mut actor, &mut got, &release).await;
            }
            assert_eq!(vec![hold, release.clone()], got, "{cmd_id}");

            // Nothing is held now.
            let answer = command(&mut remote, kind, "stop_send", params).await;
            assert_eq!(200, answer["code"], "{cmd_id}: {answer}");
            assert!(actor.try_recv().is_err(), "{cmd_id}");
        }
        stop(driver, remote).await;
    }

    /// A hold of the media player that is refused as its tap does not reach the actor: an
    /// unknown simple command gets 501, a command without an Apple TV command gets 200. The
    /// release that the library sends for each of them does.
    #[tokio::test]
    async fn a_refused_media_player_hold_is_not_sent_and_its_release_is() {
        let (tx, mut actor) = mpsc::unbounded_channel();
        let (driver, mut remote) = driver_with(DeviceAddr::new(tx), true).await;
        let kind = EntityKind::MediaPlayer;
        let release = Got::Held("stop_send", PressAndHold::Release);
        for (cmd_id, code) in [("NOT_OURS", 501), ("info", 200)] {
            let mut got = Vec::new();
            let tap = command(&mut remote, kind, cmd_id, json!({})).await;
            let request = command(&mut remote, kind, cmd_id, pressed());
            let hold = served(&mut actor, &mut got, request).await;
            assert_eq!(code, hold["code"], "{cmd_id}: {hold}");
            assert_eq!(tap["msg_data"], hold["msg_data"], "{cmd_id}");
            let params = json!({ "command": cmd_id });
            let request = command(&mut remote, kind, "stop_send", params);
            let answer = served(&mut actor, &mut got, request).await;
            assert_eq!(200, answer["code"], "{cmd_id}: {answer}");
            if got.is_empty() {
                served_until(&mut actor, &mut got, &release).await;
            }
            assert_eq!(vec![release.clone()], got, "{cmd_id}");
        }
        assert!(actor.try_recv().is_err());
        stop(driver, remote).await;
    }

    /// A hold of the media player while a key of the remote entity is held: the actor gets the
    /// release of the key before the hold of the media player.
    #[tokio::test]
    async fn a_media_player_hold_ends_a_hold_of_the_remote_entity() {
        let (tx, mut actor) = mpsc::unbounded_channel();
        let (driver, mut remote) = driver_with(DeviceAddr::new(tx), true).await;
        let mut got = Vec::new();
        let key = Got::Held("send_cmd", PressAndHold::Hold(Action::Press(ratv::Key::Up)));
        let release = Got::Held("stop_send", PressAndHold::Release);
        let volume = Got::Held("volume_up", PressAndHold::Hold(Action::VolumeUp));

        let request = command(
            &mut remote,
            EntityKind::Remote,
            "send_cmd",
            held("CURSOR_UP"),
        );
        let answer = served(&mut actor, &mut got, request).await;
        assert_eq!(200, answer["code"], "{answer}");
        let player = EntityKind::MediaPlayer;
        let request = command(&mut remote, player, "volume_up", pressed());
        let answer = served(&mut actor, &mut got, request).await;
        assert_eq!(200, answer["code"], "{answer}");
        assert_eq!(vec![key, release.clone(), volume], got);

        got.clear();
        let held = json!({ "command": "volume_up" });
        let request = command(&mut remote, player, "stop_send", held);
        let answer = served(&mut actor, &mut got, request).await;
        assert_eq!(200, answer["code"], "{answer}");
        if got.is_empty() {
            served_until(&mut actor, &mut got, &release).await;
        }
        assert_eq!(vec![release], got);
        stop(driver, remote).await;
    }

    /// With press-and-hold, the library does not hold `on`, or a request with one more
    /// parameter than `press`: they reach the actor as normal commands.
    #[tokio::test]
    async fn a_media_player_request_that_is_not_held_is_a_tap() {
        let (tx, mut actor) = mpsc::unbounded_channel();
        let (driver, mut remote) = driver_with(DeviceAddr::new(tx), true).await;
        let kind = EntityKind::MediaPlayer;
        for (cmd_id, params, action) in [
            ("on", pressed(), Action::On),
            (
                "cursor_up",
                json!({ "press": true, "repeat": 3 }),
                Action::Press(ratv::Key::Up),
            ),
        ] {
            let mut got = Vec::new();
            let request = command(&mut remote, kind, cmd_id, params);
            let answer = served(&mut actor, &mut got, request).await;
            assert_eq!(200, answer["code"], "{cmd_id}: {answer}");
            assert_eq!(vec![Got::Command(RemoteRun::once(action))], got, "{cmd_id}");
        }
        assert!(actor.try_recv().is_err());
        stop(driver, remote).await;
    }

    /// A command id is logged as it is. Text from the Remote is logged in quotes and on one line.
    #[test]
    fn log_names() {
        let id = Cow::Borrowed("play_pause");
        assert_eq!("play_pause", LogName(&id).to_string());
        let text = Cow::Owned("A\nB".to_owned());
        assert_eq!(r#""A\nB""#, LogName(&text).to_string());
    }

    /// A command that the Remote may send again is answered OK when the Apple TV was not
    /// connected, did not answer in time or had too many commands waiting. Other errors keep their
    /// status code. A command for a stopped actor gets 503.
    #[tokio::test]
    async fn an_error_to_send_again_is_answered_ok() {
        let (tx, mut actor) = mpsc::unbounded_channel();
        let (driver, mut remote) = driver(DeviceAddr::new(tx)).await;
        for (error, code) in [
            (ServiceError::NotConnected, 200),
            (ServiceError::Timeout, 200),
            (ServiceError::TooManyWaiting, 200),
            (ServiceError::ServiceUnavailable("pair again".into()), 503),
            (ServiceError::NotSupported("not here".into()), 501),
            (ServiceError::BadRequest("bad".into()), 400),
        ] {
            let what = format!("{error:?}");
            let (answer, _) = tokio::join!(
                command(
                    &mut remote,
                    EntityKind::MediaPlayer,
                    "play_pause",
                    json!({})
                ),
                answer_next(&mut actor, Err(error))
            );
            assert_eq!(code, answer["code"], "{what}: {answer}");
        }
        drop(actor);
        let answer = command(
            &mut remote,
            EntityKind::MediaPlayer,
            "play_pause",
            json!({}),
        )
        .await;
        assert_eq!(503, answer["code"], "{answer}");
        assert!(answer.to_string().contains(DEVICE_STOPPED), "{answer}");
        stop(driver, remote).await;
    }

    /// A command that the parse refuses does not reach the actor: an unknown simple command of
    /// the media player is not implemented (501), as the library answers an unknown command id.
    #[tokio::test]
    async fn a_refused_command_is_not_sent() {
        let (tx, mut actor) = mpsc::unbounded_channel();
        let (driver, mut remote) = driver(DeviceAddr::new(tx)).await;
        let answer = command(&mut remote, EntityKind::MediaPlayer, "NOT_OURS", json!({})).await;
        assert_eq!(501, answer["code"], "{answer}");
        // The text of the driver, not the one of the library.
        assert!(answer.to_string().contains("Unknown command"), "{answer}");
        assert!(actor.try_recv().is_err());
        stop(driver, remote).await;
    }

    /// A command for a feature that the media player does not list is answered OK and reaches
    /// the actor, for example a volume command from an activity (ADR 0035). The handler and the
    /// library do not filter a command by the feature list.
    #[tokio::test]
    async fn a_command_for_a_feature_that_is_not_listed_reaches_the_actor() {
        let (tx, mut actor) = mpsc::unbounded_channel();
        let features = MediaFeatures {
            slider: false,
            keys: false,
            mute: false,
            shuffle: false,
            repeat: false,
            search: false,
        };
        let (driver, _device, mut remote) =
            driver_and_device(DeviceAddr::new(tx), false, features).await;
        for (cmd_id, params, action) in [
            ("volume", json!({ "volume": 42 }), Action::Volume(42)),
            ("volume_up", json!({}), Action::VolumeUp),
            ("mute", json!({}), Action::Mute(true)),
            (
                "shuffle",
                json!({ "shuffle": true }),
                Action::Shuffle(ShuffleMode::Songs),
            ),
            (
                "repeat",
                json!({ "repeat": "ONE" }),
                Action::Repeat(RepeatMode::One),
            ),
        ] {
            let (answer, cmd) = tokio::join!(
                command(&mut remote, EntityKind::MediaPlayer, cmd_id, params),
                answer_next(&mut actor, Ok(()))
            );
            assert_eq!(200, answer["code"], "{cmd_id}: {answer}");
            assert_eq!(RemoteRun::once(action), cmd.run, "{cmd_id}");
        }
        assert!(actor.try_recv().is_err());
        stop(driver, remote).await;
    }

    /// A command id of the Integration API that the Apple TV has no command for is answered OK
    /// and does not reach the actor: on the media player, and as a name of `send_cmd` and
    /// `send_cmd_sequence` of the remote. The name `stop_send` is answered OK there too. An
    /// unknown name in `send_cmd` is not implemented (501).
    #[tokio::test]
    async fn a_command_without_an_apple_tv_command_is_answered_ok() {
        let (tx, mut actor) = mpsc::unbounded_channel();
        let (driver, mut remote) = driver(DeviceAddr::new(tx)).await;
        let player = EntityKind::MediaPlayer;
        for cmd_id in ["digit_1", "function_red", "info", "eject", "settings"] {
            let answer = command(&mut remote, player, cmd_id, json!({})).await;
            assert_eq!(200, answer["code"], "{cmd_id}: {answer}");
        }
        let kind = EntityKind::Remote;
        let tap = json!({ "command": "DIGIT_1" });
        let answer = command(&mut remote, kind, "send_cmd", tap).await;
        assert_eq!(200, answer["code"], "{answer}");
        let sequence = json!({ "sequence": ["HOME", "record"] });
        let answer = command(&mut remote, kind, "send_cmd_sequence", sequence).await;
        assert_eq!(200, answer["code"], "{answer}");
        let stop_send = json!({ "command": "stop_send" });
        let answer = command(&mut remote, kind, "send_cmd", stop_send).await;
        assert_eq!(200, answer["code"], "{answer}");
        let sequence = json!({ "sequence": ["HOME", "STOP_SEND"] });
        let answer = command(&mut remote, kind, "send_cmd_sequence", sequence).await;
        assert_eq!(200, answer["code"], "{answer}");
        let unknown = json!({ "command": "NOT_OURS" });
        let answer = command(&mut remote, kind, "send_cmd", unknown).await;
        assert_eq!(501, answer["code"], "{answer}");
        assert!(actor.try_recv().is_err());
        stop(driver, remote).await;
    }

    /// A browse request reaches the actor with the media id and the paging, and the Remote gets
    /// the result.
    #[tokio::test]
    async fn browse_goes_to_the_actor() {
        let (tx, mut actor) = mpsc::unbounded_channel();
        let (driver, mut remote) = driver(DeviceAddr::new(tx)).await;
        let player = id(EntityKind::MediaPlayer);
        let data = json!({
            "entity_id": player,
            "media_id": "apps",
            "paging": { "page": 2, "limit": 5 },
        });
        let fake = async {
            let DeviceMsg::Browse(browse, reply) = next(&mut actor).await else {
                panic!("a browse request");
            };
            let item = MediaItem::new("apps", "Apps").items([MediaItem::new("app:x", "X")]);
            let _ = reply.send(Ok(BrowseResult::new(item).total(6)));
            browse
        };
        let (answer, browse) = tokio::join!(remote.request("browse_media", Some(data)), fake);
        let answer = answer.expect("an answer");
        assert_eq!(Some("apps"), browse.media_id.as_deref());
        assert_eq!((2, 5), (browse.paging.page, browse.paging.limit));
        assert_eq!(200, answer["code"], "{answer}");
        assert_eq!("app:x", answer["msg_data"]["media"]["items"][0]["media_id"]);

        // An error of the actor, and an actor that stopped.
        let data = json!({ "entity_id": player, "media_id": "x" });
        let fake = async {
            let DeviceMsg::Browse(_, reply) = next(&mut actor).await else {
                panic!("a browse request");
            };
            let _ = reply.send(Err(ServiceError::NotFound("Unknown media_id: x".into())));
        };
        let (answer, ()) = tokio::join!(remote.request("browse_media", Some(data.clone())), fake);
        let answer = answer.expect("an answer");
        assert_eq!(404, answer["code"], "{answer}");
        assert!(
            answer.to_string().contains("Unknown media_id: x"),
            "{answer}"
        );
        drop(actor);
        let answer = remote
            .request("browse_media", Some(data))
            .await
            .expect("an answer");
        assert_eq!(503, answer["code"], "{answer}");
        assert!(answer.to_string().contains(DEVICE_STOPPED), "{answer}");
        stop(driver, remote).await;
    }

    /// A search reaches the actor with the query, the media id, the classes and the paging, and
    /// the Remote gets the result. A failed search is logged at the level of a failed browse,
    /// without the query.
    #[tokio::test]
    async fn search_goes_to_the_actor() {
        let (tx, mut actor) = mpsc::unbounded_channel();
        let (driver, mut remote) = driver(DeviceAddr::new(tx)).await;
        let player = id(EntityKind::MediaPlayer);
        let data = json!({
            "entity_id": player,
            "query": "abbey road",
            "media_id": "am:lib/albums",
            "filter": { "media_classes": ["album", "directory"] },
            "paging": { "page": 2, "limit": 5 },
        });
        let fake = async {
            let DeviceMsg::Search(search, reply) = next(&mut actor).await else {
                panic!("a search request");
            };
            let found = MediaItem::new("am:album:1", "Abbey Road").playable();
            let _ = reply.send(Ok(SearchResult::new([found]).total(6)));
            search
        };
        let (answer, search) = tokio::join!(remote.request("search_media", Some(data)), fake);
        let answer = answer.expect("an answer");
        assert_eq!("abbey road", search.query);
        assert_eq!(Some("am:lib/albums"), search.media_id.as_deref());
        assert_eq!(vec!["album", "directory"], search.media_classes);
        assert_eq!((2, 5), (search.paging.page, search.paging.limit));
        assert!(!format!("{search:?}").contains("abbey"));
        assert_eq!(200, answer["code"], "{answer}");
        assert_eq!(
            "am:album:1", answer["msg_data"]["media"][0]["media_id"],
            "{answer}"
        );

        keep_logs();
        let data = json!({ "entity_id": player, "query": "secret words" });
        for (error, code) in [
            (
                ServiceError::ServiceUnavailable("Apple Music is busy".into()),
                503,
            ),
            (ServiceError::NotSupported("media search".into()), 501),
        ] {
            let fake = async {
                let DeviceMsg::Search(_, reply) = next(&mut actor).await else {
                    panic!("a search request");
                };
                let _ = reply.send(Err(error));
            };
            let (answer, ()) =
                tokio::join!(remote.request("search_media", Some(data.clone())), fake);
            let answer = answer.expect("an answer");
            assert_eq!(code, answer["code"], "{answer}");
        }
        let logs = take_logs();
        assert!(
            !logs.iter().any(|(_, line)| line.contains("secret")),
            "{logs:?}"
        );
        let lines: Vec<_> = logs
            .into_iter()
            .filter(|(_, line)| line.starts_with("search for"))
            .collect();
        assert_eq!(
            vec![
                (
                    Level::Warn,
                    format!(
                        "search for {player} not done: Service unavailable: Apple Music is busy"
                    )
                ),
                (
                    Level::Info,
                    format!("search for {player} not done: Not supported: media search")
                ),
            ],
            lines
        );
        stop(driver, remote).await;
    }

    /// All entities of a device share one command lane in the library, so a handler must
    /// not wait for a connect. A command while the actor connects is answered at once, and
    /// waits in the actor.
    #[tokio::test]
    async fn a_command_during_a_connect_returns_at_once() {
        local(async {
            let actor = connecting_actor("handler-connect").await;
            let (driver, mut remote) = driver(actor.clone()).await;
            for _ in 0..2 {
                let start = Instant::now();
                let answer = command(
                    &mut remote,
                    EntityKind::MediaPlayer,
                    "play_pause",
                    json!({}),
                )
                .await;
                assert_eq!(200, answer["code"], "{answer}");
                assert!(start.elapsed() < AT_ONCE, "{:?}", start.elapsed());
            }
            assert_eq!(2, waiting_commands(&actor).await);
            stop(driver, remote).await;
        })
        .await;
    }

    /// A command that wakes a Remote while its device is not connected reaches the actor at
    /// once: the library does not hold it, the actor waits for the connection itself. No link
    /// runs, so the handler finds the end of the standby first and sends `StandbyEnded` before
    /// the command.
    #[tokio::test]
    async fn a_command_that_wakes_the_remote_is_not_held_by_the_library() {
        let (tx, mut actor) = mpsc::unbounded_channel();
        let (driver, device, mut remote) =
            driver_and_device(DeviceAddr::new(tx), false, MediaFeatures::ALL).await;
        subscribe(&mut remote, &[&id(EntityKind::MediaPlayer)]).await;
        let set = |connection| device.set_connection(connection);
        set(DeviceConnection::Connected).await.expect("connected");
        remote
            .send_event("enter_standby", None)
            .await
            .expect("send the event");
        set(DeviceConnection::Disconnected)
            .await
            .expect("disconnected");

        let start = Instant::now();
        let (answer, cmd) = tokio::join!(
            command(
                &mut remote,
                EntityKind::MediaPlayer,
                "play_pause",
                json!({})
            ),
            async {
                let first = next(&mut actor).await;
                assert!(
                    matches!(first, DeviceMsg::StandbyEnded),
                    "StandbyEnded first"
                );
                answer_next(&mut actor, Ok(())).await
            }
        );
        assert_eq!(200, answer["code"], "{answer}");
        assert_eq!("play_pause", cmd.name);
        assert!(
            start.elapsed() < NO_CONNECT_WAIT_LIMIT,
            "{:?}",
            start.elapsed()
        );
        stop(driver, remote).await;
    }

    /// A command while the queue of the actor is full is dropped and answered OK, so the Remote
    /// shows no error. The commands that wait stay.
    #[tokio::test]
    async fn a_command_for_a_full_queue_is_answered_ok() {
        local(async {
            let actor = connecting_actor("handler-queue-full").await;
            let (driver, mut remote) = driver(actor.clone()).await;
            for _ in 0..=MAX_WAITING {
                let answer = command(
                    &mut remote,
                    EntityKind::MediaPlayer,
                    "play_pause",
                    json!({}),
                )
                .await;
                assert_eq!(200, answer["code"], "{answer}");
            }
            assert_eq!(MAX_WAITING, waiting_commands(&actor).await, "dropped");
            stop(driver, remote).await;
        })
        .await;
    }
}
