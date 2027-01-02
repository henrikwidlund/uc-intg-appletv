// Copyright (c) 2027 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! The Apple Music actions of the setup, the backup with the Music User Tokens, and the Music
//! User Token after a first setup and a reset.

use super::*;
use crate::apple_music::api::ApiError;
use crate::apple_music::fake::{FakeApple, Reply};
use crate::apple_music::qr;
use crate::apple_music::sign_in::{Limits, Settings, SignInError, texts};
use crate::apple_music::token;
use crate::driver::manager::tests::Extra;
use crate::setup::music::{
    REMOVE_SIGN_IN, REMOVE_TOKEN, SIGN_IN_ACTION, TOKEN_ACTION, TOKEN_FIELD,
};
use crate::test_support::{KeepEvents, WAIT_LIMIT};
use std::collections::VecDeque;
use std::net::Ipv4Addr;
use ucr_integration::setup::SetupErrorKind as K;

/// The file of a stored developer token.
const TOKEN_FILE: (&str, &str) = ("apple_music.json", r#"{"developer_token":"dev-token"}"#);
/// The title of the developer token page, and of the menu item.
const TOKEN_PAGE: &str = "Apple Music developer token";
/// The page while the developer token is checked.
const TOKEN_CHECK: &str = "Checking the developer token";
/// The title of the sign-in pages, and of the menu item.
const SIGN_IN: &str = "Sign in to Apple Music";

/// A fake Apple that gives the replies of `replies` in order, then `200` with the storefront of
/// an account.
async fn fake_apple(replies: Vec<Reply>) -> FakeApple {
    let replies = Mutex::new(VecDeque::from(replies));
    FakeApple::start(move |_| {
        replies
            .lock()
            .expect("lock")
            .pop_front()
            .unwrap_or_else(|| {
                Reply::Json(
                    200,
                    json!({ "data": [{ "id": "ch", "type": "storefronts" }] }),
                )
            })
    })
    .await
}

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

/// Answers the developer token page with `values` and returns what comes after the check.
async fn answer_token(setup: &mut SetupSession<'_>, values: Value) -> SetupStep {
    setup.answer(values).await.expect("answered");
    after_wait(setup, TOKEN_CHECK).await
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

/// The address that the sign-in page shows, after a check that the page also shows the QR code
/// of the address.
fn sign_in_address(page: &SetupPage) -> String {
    assert!(page.is_confirmation(), "{page:?}");
    let confirmation = &page.raw()["require_user_action"]["confirmation"];
    let text = confirmation["message1"]["en"].as_str().expect("the text");
    let address = text
        .strip_prefix("Open ")
        .and_then(|rest| rest.split(' ').next())
        .expect("the address");
    assert_eq!(music::sign_in_text(address), text);
    let image = confirmation["image"].as_str().expect("the QR code");
    assert_eq!(qr::png_base64(address).as_deref(), Some(image));
    address.to_owned()
}

/// Posts `token` to the sign-in page at `address`, and returns the status and the text.
async fn post_token(address: &str, token: &str) -> (u16, String) {
    let client = crate::apple_music::api::client().expect("client");
    let answer = client
        .post(format!("{address}/token"))
        .body(token.to_owned())
        .send()
        .await
        .expect("an answer");
    let status = answer.status().as_u16();
    (status, answer.text().await.expect("a body"))
}

/// A device with the Music User Token `token`.
fn signed_in(token: &str) -> DeviceConfig {
    DeviceConfig {
        apple_music_user_token: user_token(token),
        ..device()
    }
}

/// The menu has the developer token in the advanced setup, and, for an Apple TV without a Music
/// User Token, the sign-in only while a developer token is stored. Without an HTTPS client, the
/// menu has neither (see the tests of the other actions).
#[tokio::test]
async fn the_menu_with_and_without_a_developer_token() {
    local(async {
        let fake = fake_apple(Vec::new()).await;
        let cfg = device();
        for (files, normal, advanced) in [
            (
                &[][..],
                &["add", "remove", "reset", CONFIGURE_DEVICE][..],
                &[
                    "add",
                    "remove",
                    "reset",
                    "backup",
                    "restore",
                    CONFIGURE_DEVICE,
                    PAIR,
                    TOKEN_ACTION,
                ][..],
            ),
            (
                &[TOKEN_FILE][..],
                &["add", "remove", "reset", CONFIGURE_DEVICE, SIGN_IN_ACTION][..],
                &[
                    "add",
                    "remove",
                    "reset",
                    "backup",
                    "restore",
                    CONFIGURE_DEVICE,
                    PAIR,
                    TOKEN_ACTION,
                    SIGN_IN_ACTION,
                ][..],
            ),
        ] {
            let name = format!("menu-{}", files.len());
            let setup = music_setup(&name, &[&cfg], files, with_api(&fake)).await;
            let mut remote = setup.remote().await;
            let mut session = start(&mut remote, true).await;
            let menu = page(&mut session, MENU).await;
            assert_eq!(normal, menu.items("uc.action").as_slice());
            session.abort().await.expect("abort");
            let mut session = start_expert(&mut remote, true).await;
            let menu = page(&mut session, MENU).await;
            assert_eq!(advanced, menu.items("uc.action").as_slice());
            session.abort().await.expect("abort");
        }
        assert_eq!(Vec::<String>::new(), fake.paths());
    })
    .await;
}

/// An entered token is checked with the storefront `us`, stored without white space and
/// `Bearer `, and the media players get it. The page without a stored token has no checkbox.
#[tokio::test]
async fn a_developer_token_is_entered() {
    local(async {
        let fake = fake_apple(Vec::new()).await;
        let setup = music_setup("token-new", &[&device()], &[], with_api(&fake)).await;
        let mut remote = setup.remote().await;
        let mut session = start_expert(&mut remote, true).await;
        let form = menu_action(&mut session, TOKEN_ACTION, TOKEN_PAGE).await;
        assert_eq!(["info", TOKEN_FIELD], form.field_ids().as_slice());
        assert_eq!(
            "A MusicKit developer token of an Apple Developer account.",
            field_value(&form, "info")["en"]
        );
        assert_eq!("Developer token", field_label(&form, TOKEN_FIELD));
        assert!(form.field(TOKEN_FIELD).expect("field")["field"]["password"].is_object());
        let step = answer_token(&mut session, json!({ TOKEN_FIELD: " Bearer eyJ.tok-en\n" })).await;
        assert_eq!(SetupResult::Completed, result(step));
        assert_eq!(
            Some(json!({ "developer_token": "eyJ.tok-en" })),
            token_file(&setup)
        );
        assert_eq!(Some("eyJ.tok-en".to_owned()), stored_token(&setup));
        let seen = fake.take();
        assert_eq!(1, seen.len());
        assert_eq!("/v1/storefronts/us", seen[0].path);
        assert_eq!(Some("Bearer eyJ.tok-en"), seen[0].authorization.as_deref());
        // `config.json` has no developer token.
        let config = std::fs::read_to_string(setup.running.dir.join("config.json")).expect("read");
        assert!(!config.contains("eyJ.tok-en"), "{config}");
    })
    .await;
}

/// With a stored token, the page says so and has the checkbox. An empty field, white space only
/// and `Bearer ` only keep the token, with no request.
#[tokio::test]
async fn an_empty_field_keeps_the_developer_token() {
    local(async {
        let fake = fake_apple(Vec::new()).await;
        let setup = music_setup("token-keep", &[&device()], &[TOKEN_FILE], with_api(&fake)).await;
        let mut remote = setup.remote().await;
        for text in ["", "  \n", "Bearer ", " bearer  "] {
            let mut session = start_expert(&mut remote, true).await;
            let form = menu_action(&mut session, TOKEN_ACTION, TOKEN_PAGE).await;
            assert_eq!(
                ["info", "stored", TOKEN_FIELD, REMOVE_TOKEN],
                form.field_ids().as_slice()
            );
            assert_eq!("A token is stored.", field_value(&form, "stored")["en"]);
            assert_eq!("Remove the token", field_label(&form, REMOVE_TOKEN));
            assert_eq!(false, *field_value(&form, REMOVE_TOKEN));
            let values = json!({ TOKEN_FIELD: text, REMOVE_TOKEN: "false" });
            assert_eq!(SetupResult::Completed, last(&mut session, values).await);
            assert_eq!(
                Some("dev-token".to_owned()),
                stored_token(&setup),
                "{text:?}"
            );
            assert_eq!(
                Some(json!({ "developer_token": "dev-token" })),
                token_file(&setup)
            );
        }
        assert_eq!(Vec::<String>::new(), fake.paths());
    })
    .await;
}

/// The checkbox removes the token, also when a token is entered, with no request. Then the menu
/// has no sign-in.
#[tokio::test]
async fn the_developer_token_is_removed() {
    local(async {
        for (name, entered) in [("token-remove", ""), ("token-remove-entered", "new-token")] {
            let fake = fake_apple(Vec::new()).await;
            let setup = music_setup(name, &[&device()], &[TOKEN_FILE], with_api(&fake)).await;
            let mut remote = setup.remote().await;
            let mut session = start_expert(&mut remote, true).await;
            menu_action(&mut session, TOKEN_ACTION, TOKEN_PAGE).await;
            let values = json!({ TOKEN_FIELD: entered, REMOVE_TOKEN: "true" });
            assert_eq!(SetupResult::Completed, last(&mut session, values).await);
            assert_eq!(None, stored_token(&setup));
            assert_eq!(None, token_file(&setup));
            assert_eq!(Vec::<String>::new(), fake.paths());
            let mut session = start(&mut remote, true).await;
            let menu = page(&mut session, MENU).await;
            assert!(
                !menu.items("uc.action").contains(&SIGN_IN_ACTION),
                "{menu:?}"
            );
            session.abort().await.expect("abort");
        }
    })
    .await;
}

/// A token that cannot be used, or that Apple does not accept, shows the page again with why,
/// and nothing is stored. A token that passes ends the setup.
#[tokio::test]
async fn refused_developer_tokens_show_the_page_again() {
    local(async {
        let fake = fake_apple(vec![
            Reply::Status(401),
            Reply::Status(403),
            Reply::Status(500),
            Reply::Broken,
            Reply::Redirect("/v1/storefronts/de"),
        ])
        .await;
        let setup = music_setup("token-refused", &[&device()], &[], with_api(&fake)).await;
        let mut remote = setup.remote().await;
        let mut session = start_expert(&mut remote, true).await;
        menu_action(&mut session, TOKEN_ACTION, TOKEN_PAGE).await;
        let too_long = "a".repeat(token::MAX_CHARS + 1);
        for (text, expected) in [
            ("tok<en", texts::CHARACTERS),
            ("tok en", texts::CHARACTERS),
            (too_long.as_str(), texts::TOO_LONG),
            ("refused-401", texts::DEVELOPER_REFUSED),
            ("refused-403", texts::DEVELOPER_REFUSED),
            ("status-500", texts::UNREACHABLE),
            ("broken", texts::UNREACHABLE),
            ("moved", texts::UNREACHABLE),
        ] {
            let again = shown(answer_token(&mut session, json!({ TOKEN_FIELD: text })).await);
            assert_eq!(TOKEN_PAGE, again.title(), "{text}");
            assert_eq!(Some(expected), again.error_message(), "{text}");
            assert_eq!(None, stored_token(&setup), "{text}");
            assert_eq!(None, token_file(&setup), "{text}");
        }
        assert_eq!(5, fake.paths().len());
        let step = answer_token(&mut session, json!({ TOKEN_FIELD: "good" })).await;
        assert_eq!(SetupResult::Completed, result(step));
        assert_eq!(Some("good".to_owned()), stored_token(&setup));
    })
    .await;
}

/// A failed write of `apple_music.json` ends the setup with the store error, and the token of
/// the driver does not change.
#[tokio::test]
async fn a_failed_write_of_the_developer_token() {
    local(async {
        let fake = fake_apple(Vec::new()).await;
        let setup = music_setup("token-write", &[&device()], &[], with_api(&fake)).await;
        // A folder with a file in it in place of the file: the new file cannot replace it.
        let blocked = setup.running.dir.join(token::FILE);
        std::fs::create_dir(&blocked).expect("folder");
        std::fs::write(blocked.join("x"), "x").expect("file");
        let mut remote = setup.remote().await;
        let mut session = start_expert(&mut remote, true).await;
        menu_action(&mut session, TOKEN_ACTION, TOKEN_PAGE).await;
        let step = answer_token(&mut session, json!({ TOKEN_FIELD: "good" })).await;
        assert_eq!(SetupResult::Failed("OTHER".into()), result(step));
        assert_eq!(None, stored_token(&setup));
    })
    .await;
}

/// With message tracing, the traced answer of the developer token page shows `***` for the
/// token.
#[tokio::test]
async fn message_tracing_hides_the_developer_token() {
    use tracing_subscriber::layer::SubscriberExt as _;
    let events = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::registry().with(KeepEvents(events.clone()));
    let _guard = tracing::subscriber::set_default(subscriber);
    local(async {
        let fake = fake_apple(Vec::new()).await;
        let extra = Extra {
            tracing: true,
            ..with_api(&fake)
        };
        let setup = music_setup("token-traced", &[&device()], &[], extra).await;
        let mut remote = setup.remote().await;
        let mut session = start_expert(&mut remote, true).await;
        menu_action(&mut session, TOKEN_ACTION, TOKEN_PAGE).await;
        let values = json!({ TOKEN_FIELD: "secret-dev-marker" });
        assert_eq!(
            SetupResult::Completed,
            result(answer_token(&mut session, values).await)
        );
        assert_eq!(Some("secret-dev-marker".to_owned()), stored_token(&setup));
    })
    .await;
    let lines = std::mem::take(&mut *events.lock().expect("lock"));
    let traced: Vec<&String> = lines
        .iter()
        .filter(|l| l.starts_with("ucr_integration::msg") && l.contains(TOKEN_FIELD))
        .collect();
    assert!(
        traced
            .iter()
            .any(|l| l.contains(r#""developer_token":"***""#)),
        "{traced:?}"
    );
    for line in &lines {
        assert!(!line.contains("secret-dev-marker"), "{line}");
    }
}

/// The kind and the text of each end of a sign-in without a token.
#[test]
fn sign_in_errors_have_kind_and_text() {
    let unexpected = Catalog::library().text("setup.error.unexpected");
    for (error, kind, text) in [
        (
            SignInError::Port(9091),
            K::Other,
            Text::en("The sign-in page could not be started on port 9091."),
        ),
        (
            SignInError::NoAddress,
            K::Other,
            Text::en(texts::NO_ADDRESS),
        ),
        (SignInError::Random, K::Other, unexpected),
        (
            SignInError::TimedOut,
            K::Timeout,
            Text::en(texts::TIMED_OUT),
        ),
        (
            SignInError::Check(ApiError::UserToken),
            K::AuthorizationError,
            Text::en(texts::USER_REFUSED),
        ),
        (
            SignInError::Check(ApiError::DeveloperToken),
            K::AuthorizationError,
            Text::en(texts::DEVELOPER_REFUSED),
        ),
        (
            SignInError::Check(ApiError::Status(500)),
            K::ConnectionRefused,
            Text::en(texts::UNREACHABLE),
        ),
        (
            SignInError::Check(ApiError::Unreachable),
            K::ConnectionRefused,
            Text::en(texts::UNREACHABLE),
        ),
        (
            SignInError::Check(ApiError::Timeout),
            K::ConnectionRefused,
            Text::en(texts::UNREACHABLE),
        ),
    ] {
        let setup_error = music::sign_in_error(error);
        assert_eq!(kind, setup_error.kind(), "{error}");
        assert_eq!(Some(&text), setup_error.message(), "{error}");
    }
    assert!(texts::TOO_LONG.contains(&token::MAX_CHARS.to_string()));
}

/// A sign-in: the page shows the address, the posted token is checked and stored with the Apple
/// TV, and the post gets the answer. The single device needs no device page.
#[tokio::test]
async fn a_sign_in() {
    local(async {
        let fake = fake_apple(Vec::new()).await;
        let cfg = device();
        let setup = music_setup("sign-in", &[&cfg], &[TOKEN_FILE], with_api(&fake)).await;
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, true).await;
        let wait = menu_action(&mut session, SIGN_IN_ACTION, SIGN_IN).await;
        let address = sign_in_address(&wait);
        assert!(address.starts_with("http://127.0.0.1:"), "{address}");
        let answer = post_token(&address, "user-token").await;
        assert_eq!((200, texts::SIGNED_IN.to_owned()), answer);
        let done = setup_result(&mut session).await;
        assert_eq!(SetupResult::Completed, done);
        assert_eq!(
            user_token("user-token"),
            setup.stored()[0].apple_music_user_token
        );
        let seen = fake.take();
        assert_eq!(1, seen.len());
        assert_eq!("/v1/me/storefront", seen[0].path);
        assert_eq!(Some("Bearer dev-token"), seen[0].authorization.as_deref());
        assert_eq!(Some("user-token"), seen[0].user_token.as_deref());
        // The device actor gets the token.
        until_async(
            "the token of the device",
            async || setup.running.device(&cfg.key).await,
            |d| {
                d.as_ref()
                    .is_some_and(|d| d.apple_music_user_token.is_some())
            },
        )
        .await;
        // The port is closed.
        let host = address
            .trim_start_matches("http://")
            .split('/')
            .next()
            .expect("host");
        assert!(tokio::net::TcpStream::connect(host).await.is_err());
    })
    .await;
}

/// The result of the setup, after a page of a wait.
async fn setup_result(session: &mut SetupSession<'_>) -> SetupResult {
    tokio::time::timeout(WAIT_LIMIT, session.expect_result())
        .await
        .expect("the end of the setup")
        .expect("a result")
}

/// A token that Apple does not accept ends the setup with its kind, and the Apple TV keeps its
/// old token.
#[tokio::test]
async fn refused_sign_ins() {
    local(async {
        for (name, reply, kind, text) in [
            (
                "sign-in-403",
                Reply::Status(403),
                "AUTHORIZATION_ERROR",
                texts::USER_REFUSED,
            ),
            (
                "sign-in-401",
                Reply::Status(401),
                "AUTHORIZATION_ERROR",
                texts::DEVELOPER_REFUSED,
            ),
            (
                "sign-in-500",
                Reply::Status(500),
                "CONNECTION_REFUSED",
                texts::UNREACHABLE,
            ),
            (
                "sign-in-broken",
                Reply::Broken,
                "CONNECTION_REFUSED",
                texts::UNREACHABLE,
            ),
        ] {
            let fake = fake_apple(vec![reply]).await;
            let cfg = signed_in("old-token");
            let setup = music_setup(name, &[&cfg], &[TOKEN_FILE], with_api(&fake)).await;
            let mut remote = setup.remote().await;
            let mut session = start(&mut remote, true).await;
            menu_action(&mut session, SIGN_IN_ACTION, SIGN_IN).await;
            let wait = answer(&mut session, json!({ REMOVE_SIGN_IN: "false" }), SIGN_IN).await;
            let address = sign_in_address(&wait);
            assert_eq!(
                (502, text.to_owned()),
                post_token(&address, "new-token").await
            );
            let done = setup_result(&mut session).await;
            assert_eq!(SetupResult::Failed(kind.into()), done, "{name}");
            assert_eq!(
                cfg.apple_music_user_token,
                setup.stored()[0].apple_music_user_token
            );
        }
    })
    .await;
}

/// A signed-in Apple TV shows the page with the checkbox first. A checked box removes the
/// token with no page of the sign-in; without it, a new sign-in replaces the old token.
#[tokio::test]
async fn a_sign_out_and_a_new_sign_in() {
    local(async {
        let fake = fake_apple(Vec::new()).await;
        let cfg = signed_in("old-token");
        let setup = music_setup("sign-out", &[&cfg], &[TOKEN_FILE], with_api(&fake)).await;
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, true).await;
        let form = menu_action(&mut session, SIGN_IN_ACTION, SIGN_IN).await;
        assert!(!form.is_confirmation());
        assert_eq!(["info", REMOVE_SIGN_IN], form.field_ids().as_slice());
        assert_eq!(
            "This Apple TV is signed in to Apple Music.",
            field_value(&form, "info")["en"]
        );
        assert_eq!("Remove the sign-in", field_label(&form, REMOVE_SIGN_IN));
        let values = json!({ REMOVE_SIGN_IN: "true" });
        assert_eq!(SetupResult::Completed, last(&mut session, values).await);
        assert_eq!(None, setup.stored()[0].apple_music_user_token);
        until_async(
            "the sign-out of the device",
            async || setup.running.device(&cfg.key).await,
            |d| {
                d.as_ref()
                    .is_some_and(|d| d.apple_music_user_token.is_none())
            },
        )
        .await;
        assert_eq!(Vec::<String>::new(), fake.paths());

        // Signed in again, then a new sign-in over the old one.
        let setup = music_setup("sign-in-again", &[&cfg], &[TOKEN_FILE], with_api(&fake)).await;
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, true).await;
        menu_action(&mut session, SIGN_IN_ACTION, SIGN_IN).await;
        let wait = answer(&mut session, json!({ REMOVE_SIGN_IN: "false" }), SIGN_IN).await;
        let address = sign_in_address(&wait);
        assert_eq!(200, post_token(&address, "new-token").await.0);
        assert_eq!(SetupResult::Completed, setup_result(&mut session).await);
        assert_eq!(
            user_token("new-token"),
            setup.stored()[0].apple_music_user_token
        );
    })
    .await;
}

/// Without a developer token, the menu offers the sign-in only while an Apple TV has a Music User
/// Token, and only for that Apple TV, so the one Apple TV needs no device page. Only the page
/// with the checkbox shows, with no sign-in page: without the checkbox nothing changes, with it
/// the token is removed. Then the menu has no sign-in.
#[tokio::test]
async fn a_sign_in_is_removed_without_a_developer_token() {
    local(async {
        let fake = fake_apple(Vec::new()).await;
        let cfg = signed_in("old-token");
        let den = other();
        let setup = music_setup("sign-out-no-token", &[&cfg, &den], &[], with_api(&fake)).await;
        let mut remote = setup.remote().await;
        for remove in [false, true] {
            let mut session = start(&mut remote, true).await;
            let menu = page(&mut session, MENU).await;
            assert!(
                menu.items("uc.action").contains(&SIGN_IN_ACTION),
                "{menu:?}"
            );
            let form = answer(
                &mut session,
                json!({ "uc.action": SIGN_IN_ACTION }),
                SIGN_IN,
            )
            .await;
            assert_eq!(["info", REMOVE_SIGN_IN], form.field_ids().as_slice());
            let values = json!({ REMOVE_SIGN_IN: remove.to_string() });
            assert_eq!(SetupResult::Completed, last(&mut session, values).await);
            let stored = setup.stored();
            let token = |key: &str| {
                let cfg = stored.iter().find(|d| d.key == key).expect("the device");
                cfg.apple_music_user_token.clone()
            };
            let expected = if remove {
                None
            } else {
                cfg.apple_music_user_token.clone()
            };
            assert_eq!(expected, token(&cfg.key), "{remove}");
            assert_eq!(None, token(&den.key), "{remove}");
        }
        let mut session = start(&mut remote, true).await;
        let menu = page(&mut session, MENU).await;
        assert!(
            !menu.items("uc.action").contains(&SIGN_IN_ACTION),
            "{menu:?}"
        );
        session.abort().await.expect("abort");
        assert_eq!(Vec::<String>::new(), fake.paths());
    })
    .await;
}

/// A setup that is canceled on the page of the sign-in closes the port, and the token of the
/// Apple TV does not change.
#[tokio::test]
async fn a_canceled_sign_in() {
    local(async {
        let fake = fake_apple(Vec::new()).await;
        let cfg = signed_in("old-token");
        let setup = music_setup("sign-in-cancel", &[&cfg], &[TOKEN_FILE], with_api(&fake)).await;
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, true).await;
        menu_action(&mut session, SIGN_IN_ACTION, SIGN_IN).await;
        let wait = answer(&mut session, json!({ REMOVE_SIGN_IN: "false" }), SIGN_IN).await;
        let address = sign_in_address(&wait);
        let host = address
            .trim_start_matches("http://")
            .split('/')
            .next()
            .expect("host")
            .to_owned();
        session.abort().await.expect("abort");
        until_async(
            "the closed port",
            async || tokio::net::TcpStream::connect(&host).await.is_err(),
            |closed| *closed,
        )
        .await;
        assert_eq!(
            cfg.apple_music_user_token,
            setup.stored()[0].apple_music_user_token
        );
        assert_eq!(Vec::<String>::new(), fake.paths());
    })
    .await;
}

/// A sign-in without a post ends at the time limit; a port in use and no known address end it at
/// once. Each keeps the token of the Apple TV.
#[tokio::test]
async fn sign_ins_that_end_without_a_token() {
    local(Box::pin(async {
        let taken = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = taken.local_addr().expect("address").port();
        let local = Settings {
            port: 0,
            interface: Ipv4Addr::LOCALHOST,
            url: None,
        };
        let short = Limits {
            // Own limit: the time limit of the sign-in that the test reaches.
            wait: Duration::from_millis(200),
            ..Limits::DEFAULT
        };
        let used = Settings {
            port,
            ..local.clone()
        };
        let all = Settings {
            interface: Ipv4Addr::UNSPECIFIED,
            ..local.clone()
        };
        let no_address = DeviceConfig {
            address: None,
            ..signed_in("old-token")
        };
        for (name, settings, limits, cfg, kind) in [
            (
                "sign-in-time",
                local,
                short,
                signed_in("old-token"),
                "TIMEOUT",
            ),
            (
                "sign-in-port",
                used,
                Limits::DEFAULT,
                signed_in("old-token"),
                "OTHER",
            ),
            (
                "sign-in-no-address",
                all,
                Limits::DEFAULT,
                no_address,
                "OTHER",
            ),
        ] {
            let fake = fake_apple(Vec::new()).await;
            let extra = Extra {
                sign_in: Some((settings, limits)),
                ..with_api(&fake)
            };
            let setup = music_setup(name, &[&cfg], &[TOKEN_FILE], extra).await;
            let mut remote = setup.remote().await;
            let mut session = start(&mut remote, true).await;
            menu_action(&mut session, SIGN_IN_ACTION, SIGN_IN).await;
            session
                .answer(json!({ REMOVE_SIGN_IN: "false" }))
                .await
                .expect("answered");
            let done = result(after_wait(&mut session, SIGN_IN).await);
            assert_eq!(SetupResult::Failed(kind.into()), done, "{name}");
            assert_eq!(
                cfg.apple_music_user_token,
                setup.stored()[0].apple_music_user_token
            );
        }
    }))
    .await;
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
             pairing keys, the AirPlay passwords and the Apple Music sign-ins.",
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
