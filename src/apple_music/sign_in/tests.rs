// Copyright (c) 2027 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::apple_music::fake::{FakeApple, Gate, Reply};
use crate::apple_music::token::MAX_CHARS;
use crate::test_support::{KeepEvents, WAIT_LIMIT, keep_logs, take_logs, until, until_async};
use serde_json::json;
use std::sync::atomic::AtomicUsize;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::task::JoinHandle;

const DEV: &str = "dev-token-marker";
const USER: &str = "user-token-marker";

/// The settings of a page on a free port of 127.0.0.1.
fn local() -> Settings {
    Settings {
        port: 0,
        interface: Ipv4Addr::LOCALHOST,
        url: None,
    }
}

/// The storefront of an account, as Apple answers it.
fn account() -> Reply {
    Reply::Json(
        200,
        json!({ "data": [{ "id": "ch", "type": "storefronts" }] }),
    )
}

/// A running sign-in page with a fake Apple.
struct Signing {
    /// The address of the page, with the nonce.
    address: String,
    nonce: String,
    /// The requests of the fake since the start.
    asked: Arc<AtomicUsize>,
    fake: FakeApple,
    run: JoinHandle<Result<MusicUserToken, SignInError>>,
}

impl Signing {
    /// A page with `limits` whose check gets `answer` from the fake.
    async fn start(limits: Limits, answer: impl Fn() -> Reply + Send + Sync + 'static) -> Self {
        let asked = Arc::new(AtomicUsize::new(0));
        let count = asked.clone();
        let fake = FakeApple::start(move |_| {
            count.fetch_add(1, Ordering::SeqCst);
            answer()
        })
        .await;
        let page = SignInPage::open(&local(), None).await.expect("a page");
        let address = page.address().to_owned();
        let nonce = address.rsplit('/').next().expect("nonce").to_owned();
        let developer = DeveloperToken::parse(DEV).expect("token");
        let run = tokio::spawn(page.run(fake.api(), developer, limits));
        Self {
            address,
            nonce,
            asked,
            fake,
            run,
        }
    }

    /// The host and the port of the page.
    fn host(&self) -> &str {
        let rest = self.address.trim_start_matches("http://");
        rest.split('/').next().expect("host")
    }

    async fn post(&self, body: impl Into<reqwest::Body>) -> reqwest::Response {
        client()
            .post(format!("{}/token", self.address))
            .body(body)
            .send()
            .await
            .expect("an answer")
    }

    /// The result of the sign-in.
    async fn result(self) -> Result<MusicUserToken, SignInError> {
        tokio::time::timeout(WAIT_LIMIT, self.run)
            .await
            .expect("the end of the sign-in")
            .expect("no panic")
    }
}

fn client() -> reqwest::Client {
    api::client().expect("client")
}

/// Sends `request` on a new connection to `host` and returns all that comes back.
async fn raw(host: &str, request: &str) -> Vec<u8> {
    let mut stream = TcpStream::connect(host).await.expect("connect");
    raw_on(&mut stream, request).await
}

/// Sends `request` on `stream` and returns all that comes back until the close.
async fn raw_on(stream: &mut TcpStream, request: &str) -> Vec<u8> {
    stream.write_all(request.as_bytes()).await.expect("write");
    let mut answer = Vec::new();
    tokio::time::timeout(WAIT_LIMIT, stream.read_to_end(&mut answer))
        .await
        .expect("the answer")
        .expect("read");
    answer
}

/// The status and the text of an answer, after a check of the headers that each answer has.
async fn status_and_text(response: reqwest::Response) -> (u16, String) {
    let headers = response.headers();
    assert_eq!(
        Some("no-store"),
        headers.get("cache-control").and_then(|v| v.to_str().ok())
    );
    assert_eq!(
        Some("no-referrer"),
        headers.get("referrer-policy").and_then(|v| v.to_str().ok())
    );
    let status = response.status().as_u16();
    (status, response.text().await.expect("a body"))
}

#[test]
fn settings_of_the_environment() {
    keep_logs();
    let defaults = Settings {
        port: DEFAULT_PORT,
        interface: Ipv4Addr::UNSPECIFIED,
        url: None,
    };
    assert_eq!(defaults, Settings::parse(None, None, None));
    assert_eq!(defaults, Settings::parse(Some(""), Some(" "), Some("")));
    assert_eq!(Vec::<(log::Level, String)>::new(), take_logs());
    assert_eq!(
        Settings {
            port: 9092,
            interface: Ipv4Addr::new(192, 0, 2, 4),
            url: Some("http://192.0.2.5:9091".into()),
        },
        Settings::parse(
            Some("9092"),
            Some("192.0.2.4"),
            Some("http://192.0.2.5:9091/")
        )
    );
    assert_eq!(
        Some("https://music.example".to_owned()),
        Settings::parse(None, None, Some(" https://music.example// ")).url
    );
    assert_eq!(Vec::<(log::Level, String)>::new(), take_logs());
    // Each value that cannot be used gives the default and a warning.
    for port in ["0", "65536", "port", "-1"] {
        assert_eq!(defaults, Settings::parse(Some(port), None, None), "{port}");
        let logs = take_logs();
        assert_eq!(1, logs.len(), "{port}: {logs:?}");
        assert_eq!(log::Level::Warn, logs[0].0);
        assert!(logs[0].1.starts_with(ENV_PORT), "{logs:?}");
    }
    for interface in ["::1", "host", "192.0.2.256"] {
        let settings = Settings::parse(None, Some(interface), None);
        assert_eq!(defaults, settings, "{interface}");
        let logs = take_logs();
        assert_eq!(1, logs.len(), "{interface}: {logs:?}");
        assert!(logs[0].1.starts_with(ENV_INTERFACE), "{logs:?}");
    }
    for url in [
        "192.0.2.5:9091",
        "ftp://x",
        "http://",
        "https:///",
        "HTTP://x",
    ] {
        assert_eq!(defaults, Settings::parse(None, None, Some(url)), "{url}");
        let logs = take_logs();
        assert_eq!(1, logs.len(), "{url}: {logs:?}");
        assert!(logs[0].1.starts_with(ENV_URL), "{logs:?}");
    }
}

/// The shown host: the URL first, then an interface of one address, then the local address
/// toward the Apple TV.
#[test]
fn the_shown_host() {
    let url = Settings {
        url: Some("http://192.0.2.5:9091".into()),
        ..local()
    };
    assert_eq!(
        Ok(Host::Url("http://192.0.2.5:9091")),
        shown_host(&url, None)
    );
    let interface = Settings {
        interface: Ipv4Addr::new(192, 0, 2, 4),
        ..local()
    };
    assert_eq!(
        Ok(Host::Ip(Ipv4Addr::new(192, 0, 2, 4))),
        shown_host(&interface, None)
    );
    // All addresses: the local address toward the Apple TV.
    let all = Settings {
        interface: Ipv4Addr::UNSPECIFIED,
        ..local()
    };
    let toward = Some(IpAddr::from(Ipv4Addr::LOCALHOST));
    assert_eq!(Ok(Host::Ip(Ipv4Addr::LOCALHOST)), shown_host(&all, toward));
    // No IPv4 address of the Apple TV.
    assert_eq!(Err(SignInError::NoAddress), shown_host(&all, None));
    let v6 = Some(IpAddr::from(std::net::Ipv6Addr::LOCALHOST));
    assert_eq!(Err(SignInError::NoAddress), shown_host(&all, v6));
}

#[test]
fn the_nonce_is_random_hex() {
    let a = nonce().expect("nonce");
    let b = nonce().expect("nonce");
    assert_eq!(32, a.len());
    assert!(
        a.bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
        "{a}"
    );
    assert_ne!(a, b);
}

/// The page has the developer token as a JSON string in which `<` cannot end the script.
#[test]
fn the_page_escapes_the_token() {
    assert_eq!(r#""a\u003c/script>b\"c""#, script_string("a</script>b\"c"));
    let html = page_html(&DeveloperToken::parse(DEV).expect("token"));
    assert!(
        html.contains(&format!("developerToken = \"{DEV}\";")),
        "{html}"
    );
    assert!(
        html.contains(r#"src="https://js-cdn.music.apple.com/musickit/v3/musickit.js""#),
        "{html}"
    );
    for marker in ["@BUILD@", "@TOKEN@"] {
        assert!(!html.contains(marker), "{marker}: {html}");
    }
}

#[test]
fn the_answers_of_a_checked_post() {
    for (checked, expected) in [
        (Ok(()), (StatusCode::OK, texts::SIGNED_IN)),
        (
            Err(ApiError::UserToken),
            (StatusCode::BAD_GATEWAY, texts::USER_REFUSED),
        ),
        (
            Err(ApiError::DeveloperToken),
            (StatusCode::BAD_GATEWAY, texts::DEVELOPER_REFUSED),
        ),
        (
            Err(ApiError::Status(500)),
            (StatusCode::BAD_GATEWAY, texts::UNREACHABLE),
        ),
        (
            Err(ApiError::Timeout),
            (StatusCode::BAD_GATEWAY, texts::UNREACHABLE),
        ),
    ] {
        assert_eq!(expected, post_answer(checked), "{checked:?}");
    }
}

/// The address of a page on a set interface, and of a set URL with a `/` at the end.
#[tokio::test]
async fn the_addresses_of_the_page() {
    let page = SignInPage::open(&local(), None).await.expect("a page");
    let port = page.listener.local_addr().expect("address").port();
    assert_eq!(
        format!("http://127.0.0.1:{port}/{}", page.nonce),
        page.address()
    );
    let url = Settings {
        url: Some("http://192.0.2.5:9091".into()),
        ..local()
    };
    let page = SignInPage::open(&url, None).await.expect("a page");
    assert_eq!(
        format!("http://192.0.2.5:9091/{}", page.nonce),
        page.address()
    );
}

/// A port in use, and no known address.
#[tokio::test]
async fn pages_that_cannot_open() {
    let taken = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = taken.local_addr().expect("address").port();
    let used = Settings { port, ..local() };
    let error = SignInPage::open(&used, None).await.err();
    assert_eq!(Some(SignInError::Port(port)), error);
    let all = Settings {
        interface: Ipv4Addr::UNSPECIFIED,
        ..local()
    };
    let error = SignInPage::open(&all, None).await.err();
    assert_eq!(Some(SignInError::NoAddress), error);
}

/// The page on its path, 404 on the other paths and methods. Each answer has the headers.
#[tokio::test]
async fn the_page_and_other_paths() {
    let s = Signing::start(Limits::DEFAULT, account).await;
    let page = client().get(&s.address).send().await.expect("the page");
    assert_eq!(
        Some("text/html; charset=utf-8"),
        page.headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
    );
    let (status, html) = status_and_text(page).await;
    assert_eq!(200, status);
    assert!(html.contains(DEV), "{html}");
    let base = format!("http://{}", s.host());
    for (method, path) in [
        (Method::GET, "/".to_owned()),
        (Method::GET, format!("/{}/", s.nonce)),
        (Method::GET, format!("/{}/token", s.nonce)),
        (Method::POST, format!("/{}", s.nonce)),
        (Method::POST, "/0123/token".to_owned()),
        (Method::PUT, format!("/{}/token", s.nonce)),
    ] {
        let answer = client()
            .request(method.clone(), format!("{base}{path}"))
            .body(USER)
            .send()
            .await
            .expect("an answer");
        assert_eq!(
            (404, texts::NOT_FOUND.to_owned()),
            status_and_text(answer).await,
            "{method} {path}"
        );
    }
    assert_eq!(0, s.asked.load(Ordering::SeqCst));
    s.run.abort();
}

/// A broken token, a token that is too long and a body over 8 KiB are refused and the wait goes
/// on; a good token is checked with the storefront of its account and ends the sign-in.
#[tokio::test]
async fn a_broken_token_then_a_good_one() {
    let s = Signing::start(Limits::DEFAULT, account).await;
    for (body, expected) in [
        ("tok<en".to_owned(), (400, texts::CHARACTERS)),
        (String::new(), (400, texts::CHARACTERS)),
        ("a".repeat(MAX_CHARS + 1), (400, texts::TOO_LONG)),
        ("a".repeat(MAX_BODY + 1), (413, texts::TOO_LARGE)),
    ] {
        let (status, text) = status_and_text(s.post(body.clone()).await).await;
        assert_eq!(
            (expected.0, expected.1.to_owned()),
            (status, text),
            "{}",
            body.len()
        );
    }
    assert_eq!(0, s.asked.load(Ordering::SeqCst));
    // The white space and `Bearer ` are removed, as for a stored token.
    let answer = s.post(format!(" Bearer {USER}\n")).await;
    assert_eq!(
        (200, texts::SIGNED_IN.to_owned()),
        status_and_text(answer).await
    );
    let seen = s.fake.take();
    assert_eq!(1, seen.len());
    assert_eq!("/v1/me/storefront", seen[0].path);
    assert_eq!(Some(format!("Bearer {DEV}")), seen[0].authorization);
    assert_eq!(Some(USER), seen[0].user_token.as_deref());
    let token = s.result().await.expect("a token");
    assert_eq!(USER, token.expose());
}

/// A second post while the first token is checked is refused; the first post gets its answer
/// after the check.
#[tokio::test]
async fn a_second_token() {
    let gate = Gate::new();
    let held = gate.clone();
    let s = Signing::start(Limits::DEFAULT, move || {
        Reply::Gated(held.clone(), Box::new(account()))
    })
    .await;
    let first = tokio::spawn(post_in_a_task(s.address.clone()));
    until("the check", || s.asked.load(Ordering::SeqCst) == 1).await;
    let second = s.post("other-token").await;
    assert_eq!((409, texts::SENT.to_owned()), status_and_text(second).await);
    assert!(!first.is_finished());
    gate.open();
    let first = tokio::time::timeout(WAIT_LIMIT, first)
        .await
        .expect("the answer")
        .expect("no panic");
    assert_eq!((200, texts::SIGNED_IN.to_owned()), first);
    assert_eq!(1, s.asked.load(Ordering::SeqCst));
    assert_eq!(USER, s.result().await.expect("a token").expose());
}

/// The post of [`USER`] to the page at `address`, for a task of its own.
async fn post_in_a_task(address: String) -> (u16, String) {
    let post = client().post(format!("{address}/token")).body(USER);
    status_and_text(post.send().await.expect("an answer")).await
}

/// Each failed check ends the sign-in with its error, and the post gets its text.
#[tokio::test]
async fn failed_checks() {
    for (reply, error, text) in [
        (Reply::Status(403), ApiError::UserToken, texts::USER_REFUSED),
        (
            Reply::Status(401),
            ApiError::DeveloperToken,
            texts::DEVELOPER_REFUSED,
        ),
        (
            Reply::Status(500),
            ApiError::Status(500),
            texts::UNREACHABLE,
        ),
        (Reply::Broken, ApiError::Unreachable, texts::UNREACHABLE),
    ] {
        let s = Signing::start(Limits::DEFAULT, move || reply.clone()).await;
        let answer = s.post(USER).await;
        assert_eq!((502, text.to_owned()), status_and_text(answer).await);
        assert_eq!(Err(SignInError::Check(error)), s.result().await.map(|_| ()));
    }
}

/// A fifth connection is closed at once; the first four stay open. When one ends, the page
/// serves a new one.
#[tokio::test]
async fn a_fifth_connection() {
    let s = Signing::start(Limits::DEFAULT, account).await;
    let mut open = Vec::new();
    for _ in 0..MAX_CONNECTIONS {
        open.push(TcpStream::connect(s.host()).await.expect("connect"));
    }
    let mut fifth = TcpStream::connect(s.host()).await.expect("connect");
    let mut byte = [0; 1];
    let read = tokio::time::timeout(WAIT_LIMIT, fifth.read(&mut byte))
        .await
        .expect("the close");
    assert!(matches!(read, Ok(0) | Err(_)), "{read:?}");
    // The first connection still gets the page.
    let head = format!("GET /{} HTTP/1.1\r\nHost: x\r\n\r\n", s.nonce);
    let answer = raw_on(&mut open[0], &head).await;
    assert!(answer.starts_with(b"HTTP/1.1 200 OK"), "{answer:?}");
    let page = until_async(
        "the page on a free place",
        async || {
            client()
                .get(&s.address)
                .send()
                .await
                .ok()
                .map(|r| r.status())
        },
        Option::is_some,
    )
    .await;
    assert_eq!(Some(StatusCode::OK), page);
    s.run.abort();
}

/// A connection that sends no complete request in time is closed, and the wait goes on.
#[tokio::test]
async fn a_slow_request() {
    let limits = Limits {
        // Own limit: the time of a request that the test checks.
        request: Duration::from_millis(300),
        ..Limits::DEFAULT
    };
    let s = Signing::start(limits, account).await;
    let start = std::time::Instant::now();
    let mut slow = TcpStream::connect(s.host()).await.expect("connect");
    slow.write_all(b"GET / HTTP/1.1\r\n").await.expect("write");
    let mut rest = Vec::new();
    // The end of the read is the close: an end of the stream or a reset.
    let _ = tokio::time::timeout(WAIT_LIMIT, slow.read_to_end(&mut rest))
        .await
        .expect("the close");
    assert!(start.elapsed() >= limits.request, "{:?}", start.elapsed());
    // A post that sends its body too slowly.
    let head = format!(
        "POST /{}/token HTTP/1.1\r\nHost: x\r\nContent-Length: 10\r\n\r\nabc",
        s.nonce
    );
    let answer = raw(s.host(), &head).await;
    assert!(answer.starts_with(b"HTTP/1.1 408"), "{answer:?}");
    assert_eq!(0, s.asked.load(Ordering::SeqCst));
    let (status, _) = status_and_text(s.post(USER).await).await;
    assert_eq!(200, status);
    assert!(s.result().await.is_ok());
}

/// Without a post, the sign-in ends after 5 minutes, and the port closes.
#[tokio::test(start_paused = true)]
async fn the_time_limit() {
    let page = SignInPage::open(&local(), None).await.expect("a page");
    let at = page.listener.local_addr().expect("address");
    let api = Api::new(client(), "http://127.0.0.1:9");
    let developer = DeveloperToken::parse(DEV).expect("token");
    let start = Instant::now();
    let result = page.run(api, developer, Limits::DEFAULT).await;
    assert_eq!(Err(SignInError::TimedOut), result.map(|_| ()));
    let elapsed = start.elapsed();
    let wait = Limits::DEFAULT.wait;
    assert!(
        elapsed >= wait && elapsed < wait + Duration::from_secs(1),
        "{elapsed:?}"
    );
    assert!(TcpStream::connect(at).await.is_err());
}

/// A check that started before the time limit still ends, and its result counts.
#[tokio::test]
async fn a_started_check_ends_after_the_time_limit() {
    let limits = Limits {
        // Own limit: the test waits it out while the check is held, and the post must still
        // start within it under load.
        wait: Duration::from_secs(2),
        ..Limits::DEFAULT
    };
    let gate = Gate::new();
    let held = gate.clone();
    // Built before the wait starts.
    let client = client();
    let s = Signing::start(limits, move || {
        Reply::Gated(held.clone(), Box::new(account()))
    })
    .await;
    let post = client.post(format!("{}/token", s.address)).body(USER);
    let post =
        tokio::spawn(async move { status_and_text(post.send().await.expect("an answer")).await });
    until("the check", || s.asked.load(Ordering::SeqCst) == 1).await;
    // Part of the time check: the time limit passes while the check is held.
    tokio::time::sleep(limits.wait).await;
    gate.open();
    let answer = tokio::time::timeout(WAIT_LIMIT, post)
        .await
        .expect("the answer")
        .expect("no panic");
    assert_eq!((200, texts::SIGNED_IN.to_owned()), answer);
    assert_eq!(USER, s.result().await.expect("a token").expose());
}

/// A dropped sign-in closes its port and its connections.
#[tokio::test]
async fn a_drop_closes_the_port() {
    let s = Signing::start(Limits::DEFAULT, account).await;
    let mut open = TcpStream::connect(s.host()).await.expect("connect");
    let host = s.host().to_owned();
    s.run.abort();
    let mut byte = [0; 1];
    let read = tokio::time::timeout(WAIT_LIMIT, open.read(&mut byte))
        .await
        .expect("the close");
    assert!(matches!(read, Ok(0) | Err(_)), "{read:?}");
    until_async(
        "the closed port",
        async || TcpStream::connect(&host).await.is_err(),
        |closed| *closed,
    )
    .await;
}

/// The test that runs in the child process of [`no_token_and_no_nonce_at_trace`].
const TRACE_CHILD: &str = "apple_music::sign_in::tests::trace_in_the_child";
/// The environment variable that tells the child process to run.
const TRACE_CHILD_VAR: &str = "UC_TEST_SIGN_IN_TRACE_CHILD";

/// Runs only in the child process of [`no_token_and_no_nonce_at_trace`]: a sign-in with the
/// page, a broken post and a good post at trace level, with the `log` lines and the tracing
/// events of all crates kept.
#[test]
#[ignore = "runs in the child process of no_token_and_no_nonce_at_trace"]
fn trace_in_the_child() {
    use tracing_subscriber::layer::SubscriberExt as _;
    if env::var_os(TRACE_CHILD_VAR).is_none() {
        return;
    }
    keep_logs();
    log::set_max_level(log::LevelFilter::Trace);
    let events = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::registry().with(KeepEvents(events.clone()));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let nonce = tracing::subscriber::with_default(subscriber, || {
        runtime.block_on(async {
            let s = Signing::start(Limits::DEFAULT, account).await;
            let nonce = s.nonce.clone();
            let page = format!("GET /{nonce} HTTP/1.1\r\nHost: x\r\n\r\n");
            assert!(raw(s.host(), &page).await.starts_with(b"HTTP/1.1 200"));
            for (body, status) in [(format!("{USER}<"), "400"), (USER.to_owned(), "200")] {
                let post = format!(
                    "POST /{nonce}/token HTTP/1.1\r\nHost: x\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                let answer = raw(s.host(), &post).await;
                let head = format!("HTTP/1.1 {status}");
                assert!(answer.starts_with(head.as_bytes()), "{answer:?}");
            }
            s.result().await.expect("a token");
            nonce
        })
    });
    let mut lines: Vec<String> = take_logs().into_iter().map(|(_, line)| line).collect();
    let events = std::mem::take(&mut *events.lock().expect("lock"));
    println!("{} log lines, {} tracing events", lines.len(), events.len());
    lines.extend(events);
    assert_ne!(0, lines.len());
    for line in &lines {
        println!("{line}");
        for secret in [DEV, USER, nonce.as_str()] {
            assert!(!line.contains(secret), "{secret}: {line}");
        }
    }
}

/// At trace level, no log line and no tracing event of any crate has a token or the nonce: the
/// driver, hyper and reqwest of the test client.
#[test]
fn no_token_and_no_nonce_at_trace() {
    let exe = env::current_exe().expect("the test binary");
    let output = std::process::Command::new(exe)
        .args(["--exact", TRACE_CHILD, "--ignored", "--nocapture"])
        .env(TRACE_CHILD_VAR, "1")
        .output()
        .expect("the child runs");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains("1 passed"), "{stdout}\n{stderr}");
}
