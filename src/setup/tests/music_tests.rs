// Copyright (c) 2027 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! The Apple Music action of the setup, the backup with the Music User Tokens, and the Music
//! User Token after a first setup and a reset.

use super::*;
use crate::apple_music::fake::{FakeApple, Reply};
use crate::apple_music::token;
use crate::driver::manager::tests::Extra;
use crate::setup::music::{ACTION, ENABLED, REMOVE_USER_TOKEN, USER_TOKEN_FIELD, texts};
use crate::test_support::KeepEvents;

/// The file of a stored developer token.
const TOKEN_FILE: (&str, &str) = ("apple_music.json", r#"{"developer_token":"dev-token"}"#);
/// A driver with `devices` and the `files` in its configuration directory, and `extra`.
#[allow(clippy::future_not_send, reason = "the fake actors are in an `Rc`")]
async fn music_setup(
    name: &str,
    devices: &[&DeviceConfig],
    files: &[(&str, &str)],
    extra: Extra,
) -> Setup {
    let (actors, start) = fake_actors();
    let network = Arc::<FakeNetwork>::default();
    let name = format!("setup-am-{name}");
    let running = Box::pin(Running::start_extra(
        &name,
        devices,
        files,
        start,
        Arc::clone(&network),
        extra,
    ))
    .await;
    Setup {
        running,
        network,
        actors,
    }
}

/// [`Extra`] with the API of `fake`.
fn with_api(fake: &FakeApple) -> Extra {
    Extra {
        api: Some(fake.api()),
        ..Extra::default()
    }
}

/// The developer token of the running driver.
fn stored_token(setup: &Setup) -> Option<String> {
    let token = setup.running.developer_token.borrow();
    token.as_ref().map(|t| t.expose().to_owned())
}

/// The content of `apple_music.json`, if the file is there.
fn token_file(setup: &Setup) -> Option<Value> {
    let text = std::fs::read(setup.running.dir.join(token::FILE)).ok()?;
    Some(serde_json::from_slice(&text).expect("json"))
}

/// The next step after `title` if it shows: a page of a wait that the library shows only when
/// the work takes longer than its page delay.
async fn after_wait(setup: &mut SetupSession<'_>, title: &str) -> SetupStep {
    match setup.next().await.expect("a step") {
        SetupStep::Page(page) if page.title() == title && page.is_confirmation() => {
            setup.next().await.expect("a step")
        }
        step => step,
    }
}

/// The result of a step.
fn result(step: SetupStep) -> SetupResult {
    match step {
        SetupStep::Done(result) => result,
        SetupStep::Page(page) => panic!("a page: {page:?}"),
    }
}

/// The page of a step.
fn shown(step: SetupStep) -> SetupPage {
    match step {
        SetupStep::Page(page) => page,
        SetupStep::Done(result) => panic!("the end: {result:?}"),
    }
}

/// A device with the Music User Token `token`.
fn signed_in(token: &str) -> DeviceConfig {
    DeviceConfig {
        apple_music_user_token: user_token(token),
        ..device()
    }
}

/// The backup has the Music User Token of a device and not the developer token, and says that it
/// holds the sign-ins. A restore on a driver without a developer token stores the token again.
#[tokio::test]
async fn the_backup_has_the_user_tokens() {
    local(async {
        let cfg = signed_in("user-token");
        let setup = music_setup("backup-token", &[&cfg], &[TOKEN_FILE], Extra::default()).await;
        let mut remote = setup.remote().await;
        let mut session = start_expert(&mut remote, true).await;
        page(&mut session, MENU).await;
        let backup = answer(&mut session, json!({ "uc.action": "backup" }), "Backup").await;
        assert_eq!(
            "To back up, copy the text in the field below and keep it safe: it holds the \
             pairing keys, the AirPlay passwords and the Apple Music user tokens.",
            field_value(&backup, "uc.info")["en"]
        );
        let text = field_value(&backup, "uc.config")
            .as_str()
            .expect("text")
            .to_owned();
        let list: Value = serde_json::from_str(&text).expect("json");
        assert_eq!("user-token", list[0]["apple_music_user_token"]);
        assert!(!text.contains("dev-token"), "{text}");
        assert_eq!(SetupResult::Completed, last(&mut session, json!({})).await);

        // A restore on a driver without a developer token.
        let restored = music_setup("restore-token", &[&device()], &[], Extra::default()).await;
        assert_eq!(None, stored_token(&restored));
        let mut remote = restored.remote().await;
        let mut session = start_expert(&mut remote, true).await;
        page(&mut session, MENU).await;
        let title = "Restore a backup";
        answer(&mut session, json!({ "uc.action": "restore" }), title).await;
        let result = last(&mut session, json!({ "uc.config": text })).await;
        assert_eq!(SetupResult::Completed, result);
        assert_eq!(
            user_token("user-token"),
            restored.stored()[0].apple_music_user_token
        );
        until_async(
            "the token of the restored device",
            async || restored.running.device(&cfg.key).await,
            |d| {
                d.as_ref()
                    .is_some_and(|d| d.apple_music_user_token.is_some())
            },
        )
        .await;
    })
    .await;
}

/// A first setup and a reset that pair the Apple TV of a device with a Music User Token keep the
/// token.
#[tokio::test]
async fn a_first_setup_and_a_reset_keep_the_sign_in() {
    local(async {
        let cfg = signed_in("user-token");
        for reset in [false, true] {
            let name = if reset {
                "reset-sign-in"
            } else {
                "first-sign-in"
            };
            let setup = Setup::start(name, &[&cfg], vec![found_again()]).await;
            let mut remote = setup.remote().await;
            let mut session = start(&mut remote, reset).await;
            if reset {
                page(&mut session, MENU).await;
                answer(&mut session, json!({ "uc.action": "reset" }), CHOICE).await;
                answer(&mut session, json!({ "uc.choice": cfg.key }), PIN).await;
            } else {
                to_pin_page(&mut session, &cfg.key).await;
            }
            answer(&mut session, json!({ "pin": "1234" }), DEVICE).await;
            assert_eq!(SetupResult::Completed, last(&mut session, json!({})).await);
            let stored = setup.stored();
            assert_eq!(new_credentials(), stored[0].credentials, "reset: {reset}");
            assert_eq!(
                user_token("user-token"),
                stored[0].apple_music_user_token,
                "reset: {reset}"
            );
        }
    })
    .await;
}

/// The Apple Music page, and the menu item.
const PAGE: &str = "Apple Music";

/// A fake Apple with a web player whose script has `token`. It refuses the Music User Token
/// check while `refuse` is set.
async fn fake_web_player(token: &str, refuse: bool) -> FakeApple {
    let token = token.to_owned();
    FakeApple::start(move |path| {
        crate::apple_music::web_player::tests::web_player(path, &token).unwrap_or_else(|| {
            if refuse && path.starts_with("/v1/me/") {
                return Reply::Status(403);
            }
            let storefront = json!({ "data": [{ "id": "fr", "type": "storefronts" }] });
            Reply::Json(200, storefront)
        })
    })
    .await
}

/// The stored Music User Token of the only device.
fn stored_user(setup: &Setup) -> Value {
    let text = std::fs::read(setup.running.dir.join("config.json")).expect("read");
    let list: Value = serde_json::from_slice(&text).expect("json");
    list[0]["apple_music_user_token"].clone()
}

/// The web player needs no developer token: the driver loads one, checks the entered Music User
/// Token with it, and stores both. Then the page can remove the sign-in, and turn it off.
#[tokio::test]
async fn the_web_player_with_a_user_token() {
    local(async {
        let web = crate::apple_music::web_player::tests::web_token(40);
        let fake = fake_web_player(&web, false).await;
        let setup = music_setup("web-on", &[&device()], &[], with_api(&fake)).await;
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, true).await;
        let form = menu_action(&mut session, ACTION, PAGE).await;
        assert_eq!(
            ["info", ENABLED, "steps", USER_TOKEN_FIELD],
            form.field_ids().as_slice()
        );
        let steps = field_value(&form, "steps")["en"].as_str().expect("text");
        assert_eq!(5, steps.lines().count(), "{steps}");
        assert!(steps.contains("\n4. Select _Cookies_"), "{steps}");
        // An entered token turns it on also without the checkbox.
        let values = json!({ ENABLED: "false", USER_TOKEN_FIELD: " user-tok\n" });
        session.answer(values).await.expect("answered");
        let step = after_wait(&mut session, "Checking Apple Music").await;
        assert_eq!(SetupResult::Completed, result(step));
        assert_eq!(Some(web.clone()), stored_token(&setup));
        assert_eq!(Some(json!({ "developer_token": web })), token_file(&setup));
        assert_eq!("user-tok", stored_user(&setup));
        let seen = fake.take();
        let check = seen.last().expect("a request");
        assert_eq!("/v1/me/storefront", check.path);
        assert_eq!(Some("user-tok"), check.user_token.as_deref());

        // The menu has one Apple Music action.
        let mut session = start_expert(&mut remote, true).await;
        let menu = page(&mut session, MENU).await;
        let actions = menu.items("uc.action");
        assert_eq!(1, actions.iter().filter(|a| a.contains("music")).count());
        session.abort().await.expect("abort");

        let mut session = start(&mut remote, true).await;
        menu_action(&mut session, ACTION, PAGE).await;
        let values = json!({ ENABLED: "true", USER_TOKEN_FIELD: "", REMOVE_USER_TOKEN: "true" });
        session.answer(values).await.expect("answered");
        let step = after_wait(&mut session, "Checking Apple Music").await;
        assert_eq!(SetupResult::Completed, result(step));
        assert_eq!(Value::Null, stored_user(&setup));

        let mut session = start(&mut remote, true).await;
        menu_action(&mut session, ACTION, PAGE).await;
        let values = json!({ ENABLED: "false", USER_TOKEN_FIELD: "" });
        assert_eq!(SetupResult::Completed, last(&mut session, values).await);
        assert_eq!(None, stored_token(&setup));
        assert_eq!(None, token_file(&setup));
    })
    .await;
}

/// A Music User Token that Apple refuses shows the page again, and nothing is stored.
#[tokio::test]
async fn the_web_player_with_a_refused_user_token() {
    local(async {
        let web = crate::apple_music::web_player::tests::web_token(40);
        let fake = fake_web_player(&web, true).await;
        let setup = music_setup("web-refused", &[&device()], &[], with_api(&fake)).await;
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, true).await;
        menu_action(&mut session, ACTION, PAGE).await;
        let values = json!({ ENABLED: "true", USER_TOKEN_FIELD: "user-tok" });
        session.answer(values).await.expect("answered");
        let again = shown(after_wait(&mut session, "Checking Apple Music").await);
        assert_eq!(PAGE, again.title());
        assert!(format!("{:?}", again.raw()).contains(texts::USER_REFUSED));
        assert_eq!(None, stored_token(&setup));
        assert_eq!(Value::Null, stored_user(&setup));
        session.abort().await.expect("abort");
    })
    .await;
}

/// A failed write of `apple_music.json` ends the setup with the store error, and the token of
/// the driver does not change.
#[tokio::test]
async fn a_failed_write_of_the_web_player_token() {
    local(async {
        let web = crate::apple_music::web_player::tests::web_token(40);
        let fake = fake_web_player(&web, false).await;
        let setup = music_setup("web-write", &[&device()], &[], with_api(&fake)).await;
        // A folder with a file in it in place of the file: the new file cannot replace it.
        let blocked = setup.running.dir.join(token::FILE);
        std::fs::create_dir(&blocked).expect("folder");
        std::fs::write(blocked.join("x"), "x").expect("file");
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, true).await;
        menu_action(&mut session, ACTION, PAGE).await;
        let values = json!({ ENABLED: "true", USER_TOKEN_FIELD: "" });
        session.answer(values).await.expect("answered");
        let step = after_wait(&mut session, "Checking Apple Music").await;
        assert_eq!(SetupResult::Failed("OTHER".into()), result(step));
        assert_eq!(None, stored_token(&setup));
    })
    .await;
}

/// An own developer token from an earlier version is replaced.
#[tokio::test]
async fn an_old_developer_token_is_replaced() {
    local(async {
        let web = crate::apple_music::web_player::tests::web_token(40);
        let fake = fake_web_player(&web, false).await;
        let setup = music_setup("web-old", &[&device()], &[TOKEN_FILE], with_api(&fake)).await;
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, true).await;
        menu_action(&mut session, ACTION, PAGE).await;
        let values = json!({ ENABLED: "true", USER_TOKEN_FIELD: "" });
        session.answer(values).await.expect("answered");
        let step = after_wait(&mut session, "Checking Apple Music").await;
        assert_eq!(SetupResult::Completed, result(step));
        assert_eq!(Some(web), stored_token(&setup));
    })
    .await;
}

/// With message tracing, the traced answer of the page shows `***` for the media user token.
#[tokio::test]
async fn message_tracing_hides_the_user_token() {
    use tracing_subscriber::layer::SubscriberExt as _;
    let events = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::registry().with(KeepEvents(events.clone()));
    let _guard = tracing::subscriber::set_default(subscriber);
    local(async {
        let web = crate::apple_music::web_player::tests::web_token(40);
        let fake = fake_web_player(&web, false).await;
        let extra = Extra {
            tracing: true,
            ..with_api(&fake)
        };
        let setup = music_setup("web-traced", &[&device()], &[], extra).await;
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, true).await;
        menu_action(&mut session, ACTION, PAGE).await;
        let values = json!({ ENABLED: "true", USER_TOKEN_FIELD: "secret-user-marker" });
        session.answer(values).await.expect("answered");
        let step = after_wait(&mut session, "Checking Apple Music").await;
        assert_eq!(SetupResult::Completed, result(step));
        assert_eq!("secret-user-marker", stored_user(&setup));
    })
    .await;
    let lines = std::mem::take(&mut *events.lock().expect("lock"));
    assert!(
        lines
            .iter()
            .any(|l| l.contains(r#""media_user_token":"***""#))
    );
    for line in &lines {
        assert!(!line.contains("secret-user-marker"), "{line}");
    }
}
