// Copyright (c) 2027 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! The sign-in page of Apple Music: a small web page on its own port, open only while the setup
//! waits for a sign-in. The page loads `MusicKit` JS from Apple, signs the user in, and posts the
//! Music User Token back. The driver checks the token with Apple and answers the post with the
//! result.
//!
//! The address has a random part (the nonce), so only the user who sees the setup page can open
//! it. The page serves at most [`MAX_CONNECTIONS`] connections, each for one request, and takes
//! one token. It ends when a token was checked, at the time limit, or when its future is dropped,
//! for example when the setup is aborted.

use super::api::{self, Api, ApiError, Auth};
use super::token::{DeveloperToken, MusicUserToken, TokenError};
use bytes::Bytes;
use http_body_util::{BodyExt as _, Full};
use hyper::body::Incoming;
use hyper::header::{CACHE_CONTROL, CONTENT_TYPE, HeaderValue, REFERRER_POLICY};
use hyper::server::conn::http1;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use log::{info, warn};
use ring::rand::SecureRandom as _;
use std::convert::Infallible;
use std::env::{self, VarError};
use std::fmt::Write as _;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::pin::pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot};
use tokio::task::JoinSet;
use tokio::time::Instant;

/// The port of the sign-in page.
pub const ENV_PORT: &str = "UC_APPLE_MUSIC_SIGN_IN_PORT";
/// The IPv4 address that the sign-in page listens on.
pub const ENV_INTERFACE: &str = "UC_APPLE_MUSIC_SIGN_IN_INTERFACE";
/// The address of the sign-in page that the setup shows, without the random part.
pub const ENV_URL: &str = "UC_APPLE_MUSIC_SIGN_IN_URL";
/// The port without [`ENV_PORT`].
pub const DEFAULT_PORT: u16 = 9091;
/// The most connections that the page serves at a time. A connection over it is closed at once.
pub const MAX_CONNECTIONS: usize = 4;
/// The most bytes of a posted token.
pub const MAX_BODY: usize = 8 * 1024;
/// The bytes of a longer body that are still read and dropped, so that the answer reaches the
/// client before the connection closes.
const DRAIN: usize = 64 * 1024;
/// The random bytes of the nonce.
const NONCE_BYTES: usize = 16;
/// The wait after an accept error.
const ACCEPT_RETRY: Duration = Duration::from_millis(100);

/// The texts of the sign-in and of the developer token page, for the setup and for the answers
/// of the page.
pub mod texts {
    pub const SIGNED_IN: &str = "You are signed in to Apple Music. You can close this page.";
    pub const USER_REFUSED: &str = "Apple Music did not accept the sign-in.";
    pub const DEVELOPER_REFUSED: &str = "Apple Music did not accept the developer token.";
    pub const UNREACHABLE: &str = "Apple Music could not be reached.";
    pub const TIMED_OUT: &str = "The sign-in to Apple Music did not end in time.";
    pub const NO_ADDRESS: &str =
        "The address of the sign-in page is not known. Set UC_APPLE_MUSIC_SIGN_IN_URL.";
    pub const CHARACTERS: &str = "The token has characters that are not allowed.";
    pub const TOO_LONG: &str = "The token is too long (4096 characters at most).";
    pub const UNREADABLE: &str = "The token could not be read.";
    pub const SENT: &str = "A token was sent already.";
    pub const TOO_LARGE: &str = "The token is too large.";
    pub const SLOW: &str = "The request took too long.";
    pub const ENDED: &str = "The sign-in has ended.";
    pub const NOT_FOUND: &str = "Not found.";
}

/// The time limits of a sign-in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// How long the page waits for a token. A check with Apple that has started still ends.
    pub wait: Duration,
    /// How long a connection may take to send its request.
    pub request: Duration,
    /// How long the page waits, after the check, until its answer to the post is written.
    pub answer: Duration,
}

impl Limits {
    /// 5 minutes to wait, 10 s for a request, 1 s for the answer.
    pub const DEFAULT: Self = Self {
        wait: Duration::from_mins(5),
        request: Duration::from_secs(10),
        answer: Duration::from_secs(1),
    };
}

/// Where the sign-in page listens and which address the setup shows. Read at each sign-in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// [`ENV_PORT`], or [`DEFAULT_PORT`].
    pub port: u16,
    /// [`ENV_INTERFACE`], or all IPv4 addresses.
    pub interface: Ipv4Addr,
    /// [`ENV_URL`] without a `/` at the end.
    pub url: Option<String>,
}

impl Settings {
    /// The settings of the environment, see [`Self::parse`].
    pub fn from_env() -> Self {
        Self::parse(
            read(ENV_PORT).as_deref(),
            read(ENV_INTERFACE).as_deref(),
            read(ENV_URL).as_deref(),
        )
    }

    /// The settings of the values of the three variables. A missing or empty value gives the
    /// default. A value that cannot be used gives the default and a warning: a port that is not a
    /// number from 1 to 65535, an interface that is not an IPv4 address, or a URL that does not
    /// start with `http://` or `https://`.
    pub fn parse(port: Option<&str>, interface: Option<&str>, url: Option<&str>) -> Self {
        let port = given(port).map_or(DEFAULT_PORT, |text| match text.parse::<u16>() {
            Ok(port) if port != 0 => port,
            _ => {
                warn!("{ENV_PORT}={text:?} is not a port from 1 to 65535: using {DEFAULT_PORT}");
                DEFAULT_PORT
            }
        });
        let interface = given(interface).map_or(Ipv4Addr::UNSPECIFIED, |text| {
            text.parse().unwrap_or_else(|_| {
                warn!("{ENV_INTERFACE}={text:?} is not an IPv4 address: using 0.0.0.0");
                Ipv4Addr::UNSPECIFIED
            })
        });
        let url = given(url).and_then(|text| {
            let url = text.trim_end_matches('/');
            let usable = ["http://", "https://"]
                .iter()
                .any(|scheme| url.len() > scheme.len() && url.starts_with(scheme));
            if usable {
                Some(url.to_owned())
            } else {
                warn!(
                    "{ENV_URL}={text:?} does not start with http:// or https://: the driver finds \
                     the address"
                );
                None
            }
        });
        Self {
            port,
            interface,
            url,
        }
    }
}

/// The value of the variable `name`. A value that is not valid Unicode gives `None` and a
/// warning.
fn read(name: &str) -> Option<String> {
    match env::var(name) {
        Ok(value) => Some(value),
        Err(VarError::NotPresent) => None,
        Err(VarError::NotUnicode(_)) => {
            warn!("{name} is not valid Unicode: using the default");
            None
        }
    }
}

/// `value` without white space at both ends. `None` for an empty value.
fn given(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|v| !v.is_empty())
}

/// Why a sign-in ended without a token. The texts have no token and no address.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SignInError {
    /// The port of the page cannot be opened.
    #[error("the port {0} cannot be opened")]
    Port(u16),
    /// No address of the page is known.
    #[error("the address of the sign-in page is not known")]
    NoAddress,
    /// The system gave no random bytes for the nonce.
    #[error("no random bytes for the address")]
    Random,
    /// No token came in time.
    #[error("no sign-in in time")]
    TimedOut,
    /// The check of the token with Apple failed.
    #[error("{0}")]
    Check(ApiError),
}

/// The host that the setup shows: [`Settings::url`], else the interface when it is one address,
/// else the local IPv4 address toward `toward`, the address of the Apple TV.
fn shown_host(settings: &Settings, toward: Option<IpAddr>) -> Result<Host<'_>, SignInError> {
    if let Some(url) = &settings.url {
        return Ok(Host::Url(url));
    }
    if !settings.interface.is_unspecified() {
        return Ok(Host::Ip(settings.interface));
    }
    local_ipv4_toward(toward)
        .map(Host::Ip)
        .ok_or(SignInError::NoAddress)
}

/// The host part of the address of the page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Host<'a> {
    /// The whole address without the nonce.
    Url(&'a str),
    /// An address that gets the port.
    Ip(Ipv4Addr),
}

/// The local IPv4 address that the system picks for packets to `address`: a UDP socket that is
/// connected to it. No packet is sent. `None` without an IPv4 address, or when the system picks
/// none.
fn local_ipv4_toward(address: Option<IpAddr>) -> Option<Ipv4Addr> {
    let Some(IpAddr::V4(target)) = address else {
        return None;
    };
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    // The port of the discard service: any port works, nothing is sent.
    socket.connect((target, 9)).ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if !ip.is_unspecified() => Some(ip),
        _ => None,
    }
}

/// 16 random bytes in hex.
fn nonce() -> Result<String, SignInError> {
    let mut bytes = [0; NONCE_BYTES];
    ring::rand::SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| SignInError::Random)?;
    let mut text = String::with_capacity(NONCE_BYTES * 2);
    for b in bytes {
        let _ = write!(text, "{b:02x}");
    }
    Ok(text)
}

/// `text` as a JSON string for a script in HTML: `<` is written as `\u003c`, so the text cannot
/// end the script.
fn script_string(text: &str) -> String {
    // A JSON string of a `str` cannot fail.
    serde_json::to_string(text)
        .unwrap_or_default()
        .replace('<', "\\u003c")
}

/// The HTML of the page with the developer token.
fn page_html(developer: &DeveloperToken) -> String {
    const TEMPLATE: &str = include_str!("sign_in.html");
    TEMPLATE
        .replace("@BUILD@", &script_string(env!("CARGO_PKG_VERSION")))
        .replace("@TOKEN@", &script_string(developer.expose()))
}

/// The open port of a sign-in page, before the wait. [`Self::address`] is what the setup shows.
pub struct SignInPage {
    listener: TcpListener,
    /// The address with the nonce. A secret until the sign-in ends: never log it.
    address: String,
    nonce: String,
}

impl SignInPage {
    /// Open the port of `settings` and make the address of the page. `toward` is the address of
    /// the Apple TV, for the local address that the setup shows (see [`shown_host`]).
    pub async fn open(settings: &Settings, toward: Option<IpAddr>) -> Result<Self, SignInError> {
        let host = shown_host(settings, toward)?;
        let at = SocketAddr::from((settings.interface, settings.port));
        let listener = TcpListener::bind(at).await.map_err(|e| {
            warn!("The Apple Music sign-in page cannot listen on {at}: {e}");
            SignInError::Port(settings.port)
        })?;
        let port = listener.local_addr().map_or(settings.port, |a| a.port());
        let nonce = nonce()?;
        let address = match host {
            Host::Url(url) => format!("{url}/{nonce}"),
            Host::Ip(ip) => format!("http://{ip}:{port}/{nonce}"),
        };
        info!("The Apple Music sign-in page listens on port {port}");
        Ok(Self {
            listener,
            address,
            nonce,
        })
    }

    /// The address of the page, with the nonce.
    pub fn address(&self) -> &str {
        &self.address
    }

    /// Serve the page until a token was checked with Apple, or until [`Limits::wait`] ends
    /// without a token. The first token that passes the character check is checked with the
    /// storefront of its account (developer token `developer`, at `api`); the post gets the
    /// result, and the wait ends when that answer is written, at most [`Limits::answer`] later.
    /// The port closes when the future ends or is dropped.
    pub async fn run(
        self,
        api: Api,
        developer: DeveloperToken,
        limits: Limits,
    ) -> Result<MusicUserToken, SignInError> {
        let Self {
            listener, nonce, ..
        } = self;
        let (posts, mut posted) = mpsc::channel(1);
        let shared = Arc::new(Shared {
            page: format!("/{nonce}"),
            token: format!("/{nonce}/token"),
            html: Bytes::from(page_html(&developer)),
            taken: AtomicBool::new(false),
            posts,
            limits,
        });
        let mut server = Server {
            listener,
            slots: Arc::new(Semaphore::new(MAX_CONNECTIONS)),
            connections: JoinSet::new(),
            shared,
        };
        let post = {
            let mut wait = pin!(tokio::time::sleep(limits.wait));
            loop {
                tokio::select! {
                    Some(post) = posted.recv() => break post,
                    () = &mut wait => {
                        info!("The Apple Music sign-in did not end in time");
                        return Err(SignInError::TimedOut);
                    }
                    () = server.step() => {}
                }
            }
        };
        let Post {
            token,
            answer,
            written,
        } = post;
        let auth = Auth {
            developer,
            user: Some(token.clone()),
        };
        let checked = {
            let request = api::account_storefront();
            let deadline = Instant::now() + api::DEADLINE;
            let mut check = pin!(api.get(&request, &auth, deadline));
            // Later posts get their answer while the check runs.
            loop {
                tokio::select! {
                    checked = &mut check => break checked.map(|_| ()).map_err(|f| f.error),
                    () = server.step() => {}
                }
            }
        };
        let _ = answer.send(post_answer(checked));
        if let Some(written) = written {
            let _ = tokio::time::timeout(limits.answer, written).await;
        }
        checked.map(|()| token).map_err(SignInError::Check)
    }
}

/// The status and the text that answer the post of a token whose check gave `checked`.
const fn post_answer(checked: Result<(), ApiError>) -> (StatusCode, &'static str) {
    match checked {
        Ok(()) => (StatusCode::OK, texts::SIGNED_IN),
        Err(ApiError::UserToken) => (StatusCode::BAD_GATEWAY, texts::USER_REFUSED),
        Err(ApiError::DeveloperToken) => (StatusCode::BAD_GATEWAY, texts::DEVELOPER_REFUSED),
        Err(_) => (StatusCode::BAD_GATEWAY, texts::UNREACHABLE),
    }
}

/// What the connections of a page share.
struct Shared {
    /// The path of the page: `/<nonce>`.
    page: String,
    /// The path of the post: `/<nonce>/token`.
    token: String,
    html: Bytes,
    /// A token passed the character check: later posts are refused.
    taken: AtomicBool,
    posts: mpsc::Sender<Post>,
    limits: Limits,
}

/// The token of a post, for the check.
struct Post {
    token: MusicUserToken,
    /// Takes the answer of the post.
    answer: oneshot::Sender<(StatusCode, &'static str)>,
    /// Ends when the connection of the post has ended, so its answer is written.
    written: Option<oneshot::Receiver<()>>,
}

/// The listener and the connections of a page. A drop closes them all.
struct Server {
    listener: TcpListener,
    slots: Arc<Semaphore>,
    connections: JoinSet<()>,
    shared: Arc<Shared>,
}

impl Server {
    /// Take one connection, or the end of one. After an accept error, for example when no file
    /// descriptor is free, wait [`ACCEPT_RETRY`], so the loop does not spin. Cancel safe.
    async fn step(&mut self) {
        tokio::select! {
            accepted = self.listener.accept() => {
                let (stream, _) = match accepted {
                    Ok(accepted) => accepted,
                    Err(e) => {
                        warn!("The Apple Music sign-in page cannot accept a connection: {e}");
                        tokio::time::sleep(ACCEPT_RETRY).await;
                        return;
                    }
                };
                // A connection over the limit is closed at once.
                if let Ok(slot) = self.slots.clone().try_acquire_owned() {
                    self.connections.spawn(serve(stream, slot, self.shared.clone()));
                }
            }
            Some(_) = self.connections.join_next(), if !self.connections.is_empty() => {}
        }
    }
}

/// Serve one request on `stream`, with no keep-alive. The head must come within
/// [`Limits::request`], and the body too. The whole connection ends after the time of the
/// request, of the check with Apple and of the answer.
async fn serve(stream: TcpStream, slot: OwnedSemaphorePermit, shared: Arc<Shared>) {
    let _slot = slot;
    let limits = shared.limits;
    let deadline = Instant::now() + limits.request;
    let (written, done) = oneshot::channel::<()>();
    let done = Arc::new(Mutex::new(Some(done)));
    let service = hyper::service::service_fn(move |request| {
        let shared = shared.clone();
        let done = done.clone();
        async move { Ok::<_, Infallible>(respond(request, &shared, &done, deadline).await) }
    });
    let connection = http1::Builder::new()
        .keep_alive(false)
        .timer(TokioTimer::new())
        .header_read_timeout(limits.request)
        .serve_connection(TokioIo::new(stream), service);
    let _ = tokio::time::timeout(limits.request + api::DEADLINE + limits.answer, connection).await;
    drop(written);
}

/// The answer to one request: the page, the answer to a post, or an error.
async fn respond(
    request: Request<Incoming>,
    shared: &Shared,
    done: &Mutex<Option<oneshot::Receiver<()>>>,
    deadline: Instant,
) -> Response<Full<Bytes>> {
    let path = request.uri().path();
    let get = request.method() == Method::GET;
    if get && path == shared.page {
        return answer(
            StatusCode::OK,
            "text/html; charset=utf-8",
            shared.html.clone(),
        );
    }
    if request.method() != Method::POST || path != shared.token {
        return text(StatusCode::NOT_FOUND, texts::NOT_FOUND);
    }
    if shared.taken.load(Ordering::Acquire) {
        return text(StatusCode::CONFLICT, texts::SENT);
    }
    let body = match tokio::time::timeout_at(deadline, read_body(request.into_body())).await {
        Err(_) => return text(StatusCode::REQUEST_TIMEOUT, texts::SLOW),
        Ok(Err(_)) => return text(StatusCode::BAD_REQUEST, texts::UNREADABLE),
        Ok(Ok(None)) => return text(StatusCode::PAYLOAD_TOO_LARGE, texts::TOO_LARGE),
        Ok(Ok(Some(body))) => body,
    };
    let parsed =
        std::str::from_utf8(&body).map_or(Err(TokenError::Character), MusicUserToken::parse);
    let token = match parsed {
        Ok(token) => token,
        Err(e) => {
            info!("A posted Apple Music sign-in has a token that cannot be used");
            let problem = match e {
                TokenError::TooLong => texts::TOO_LONG,
                _ => texts::CHARACTERS,
            };
            return text(StatusCode::BAD_REQUEST, problem);
        }
    };
    if shared.taken.swap(true, Ordering::AcqRel) {
        return text(StatusCode::CONFLICT, texts::SENT);
    }
    let (reply, answered) = oneshot::channel();
    let written = done.lock().unwrap_or_else(PoisonError::into_inner).take();
    let post = Post {
        token,
        answer: reply,
        written,
    };
    if shared.posts.send(post).await.is_err() {
        return text(StatusCode::SERVICE_UNAVAILABLE, texts::ENDED);
    }
    match answered.await {
        Ok((status, body)) => text(status, body),
        Err(_) => text(StatusCode::SERVICE_UNAVAILABLE, texts::ENDED),
    }
}

/// The body of a post, at most [`MAX_BODY`] bytes. `None` for a longer body, which is still
/// read up to [`DRAIN`] more bytes.
async fn read_body(mut body: Incoming) -> Result<Option<Vec<u8>>, hyper::Error> {
    let mut bytes = Vec::new();
    let mut len = 0;
    while let Some(frame) = body.frame().await {
        let Ok(data) = frame?.into_data() else {
            continue;
        };
        len += data.len();
        if len <= MAX_BODY {
            bytes.extend_from_slice(&data);
        } else if len > MAX_BODY + DRAIN {
            break;
        }
    }
    Ok((len <= MAX_BODY).then_some(bytes))
}

/// A plain text answer.
fn text(status: StatusCode, body: &'static str) -> Response<Full<Bytes>> {
    answer(
        status,
        "text/plain; charset=utf-8",
        Bytes::from_static(body.as_bytes()),
    )
}

/// An answer that is not stored and sends no referrer.
fn answer(status: StatusCode, kind: &'static str, body: Bytes) -> Response<Full<Bytes>> {
    let mut response = Response::new(Full::new(body));
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static(kind));
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    response
}

#[cfg(test)]
mod tests;
