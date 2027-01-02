// Copyright (c) 2027 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! A fake Apple Music API for the tests: a local `hyper` server that answers each request with
//! the [`Reply`] that the test gives for its path, and keeps what it got. The tests give its
//! address to [`Api::new`](super::api::Api::new).

use super::api::{self, Api};
use bytes::Bytes;
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt as _, Full, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use serde_json::Value;
use std::convert::Infallible;
use std::io;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinHandle;

/// The answer of the fake to a request.
#[derive(Debug, Clone)]
pub(crate) enum Reply {
    /// A status with a JSON body.
    Json(u16, Value),
    /// `200` with a text body.
    Text(String),
    /// A status without a body.
    Status(u16),
    /// A redirect `302` to `location`.
    Redirect(&'static str),
    /// `reply` after `delay` of tokio time.
    After(Duration, Box<Self>),
    /// `reply` after the test opens the [`Gate`].
    Gated(Gate, Box<Self>),
    /// No answer.
    Hang,
    /// `200` with a body of `len` spaces. `length`: the head has the length; else the body is
    /// sent in chunks.
    Large { len: usize, length: bool },
    /// `200` with a body that breaks off after its first bytes.
    Broken,
}

/// Holds the [`Reply::Gated`] answers until the test opens it. Once open, it stays open: an
/// answer that comes later is not held.
#[derive(Debug, Clone)]
pub(crate) struct Gate(Arc<watch::Sender<bool>>);

impl Gate {
    /// A closed gate.
    pub fn new() -> Self {
        Self(Arc::new(watch::Sender::new(false)))
    }

    /// Lets all held answers go, and each later one.
    pub fn open(&self) {
        self.0.send_replace(true);
    }

    async fn wait(&self) {
        // The sender lives in `self`, so the wait ends only when the gate opens.
        let _ = self.0.subscribe().wait_for(|open| *open).await;
    }
}

/// A request that the fake got.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Seen {
    /// The path and the query.
    pub path: String,
    pub authorization: Option<String>,
    pub user_token: Option<String>,
}

type Answer = dyn Fn(&str) -> Reply + Send + Sync;
type Body = BoxBody<Bytes, io::Error>;

/// The fake server. It stops when it is dropped.
pub(crate) struct FakeApple {
    /// The address, as [`Api::new`] takes it.
    pub base: String,
    seen: Arc<Mutex<Vec<Seen>>>,
    task: JoinHandle<()>,
}

impl FakeApple {
    /// A fake that answers each request with `answer` of its path and query.
    pub async fn start(answer: impl Fn(&str) -> Reply + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let base = format!("http://{}", listener.local_addr().expect("address"));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let answer: Arc<Answer> = Arc::new(answer);
        let task = tokio::spawn(serve(listener, answer, seen.clone()));
        Self { base, seen, task }
    }

    /// The API of the fake, with a client as the driver builds it.
    pub fn api(&self) -> Api {
        Api::new(api::client().expect("client"), &self.base)
    }

    /// The API of the fake for a test with paused time, with a client without the time limit of
    /// the connect. With paused time, each wait for the network moves the clock to the next
    /// timer: without the connect limit that is [`api::REQUEST_TIMEOUT`] or the deadline of the
    /// test, which end at the same time.
    pub fn paused_api(&self) -> Api {
        // The client takes the provider of the process.
        super::install_crypto_provider();
        let client = reqwest::Client::builder()
            .timeout(api::REQUEST_TIMEOUT)
            .build()
            .expect("client");
        Api::new(client, &self.base)
    }

    /// The requests since the start or since the last call.
    pub fn take(&self) -> Vec<Seen> {
        std::mem::take(&mut *self.seen.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// The paths of [`Self::take`].
    pub fn paths(&self) -> Vec<String> {
        self.take().into_iter().map(|s| s.path).collect()
    }
}

impl Drop for FakeApple {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn serve(listener: TcpListener, answer: Arc<Answer>, seen: Arc<Mutex<Vec<Seen>>>) {
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let answer = answer.clone();
        let seen = seen.clone();
        tokio::spawn(async move {
            let service = hyper::service::service_fn(move |request: Request<Incoming>| {
                let header = |name: &str| {
                    request
                        .headers()
                        .get(name)
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned)
                };
                let path = request
                    .uri()
                    .path_and_query()
                    .map_or_else(String::new, ToString::to_string);
                let reply = answer(&path);
                seen.lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(Seen {
                        path,
                        authorization: header("authorization"),
                        // The API of the web player has another name for it.
                        user_token: header("music-user-token")
                            .or_else(|| header("media-user-token")),
                    });
                respond(reply)
            });
            let _ = hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(stream), service)
                .await;
        });
    }
}

/// The response of `reply`.
async fn respond(reply: Reply) -> Result<Response<Body>, Infallible> {
    let mut reply = reply;
    loop {
        match reply {
            Reply::After(delay, next) => {
                // Fake delay: a slow answer of Apple.
                tokio::time::sleep(delay).await;
                reply = *next;
            }
            Reply::Gated(gate, next) => {
                gate.wait().await;
                reply = *next;
            }
            Reply::Hang => std::future::pending::<()>().await,
            Reply::Json(code, value) => {
                let body = serde_json::to_vec(&value).expect("json");
                return Ok(response(code, full(body)));
            }
            Reply::Text(text) => return Ok(response(200, full(text.into_bytes()))),
            Reply::Status(code) => return Ok(response(code, full(Vec::new()))),
            Reply::Redirect(location) => {
                let mut response = response(302, full(Vec::new()));
                response.headers_mut().insert(
                    hyper::header::LOCATION,
                    hyper::header::HeaderValue::from_static(location),
                );
                return Ok(response);
            }
            Reply::Large { len, length: true } => return Ok(response(200, full(vec![b' '; len]))),
            Reply::Large { len, length: false } => {
                let chunks = vec![b' '; len]
                    .chunks(64 * 1024)
                    .map(|c| Ok(Frame::data(Bytes::copy_from_slice(c))))
                    .collect::<Vec<_>>();
                let body = StreamBody::new(futures::stream::iter(chunks));
                return Ok(response(200, body.boxed()));
            }
            Reply::Broken => {
                let parts = vec![
                    Ok(Frame::data(Bytes::from_static(b"{\"data\": ["))),
                    Err(io::Error::other("broken")),
                ];
                let body = StreamBody::new(futures::stream::iter(parts));
                return Ok(response(200, body.boxed()));
            }
        }
    }
}

fn full(body: Vec<u8>) -> Body {
    Full::new(Bytes::from(body))
        .map_err(|never| match never {})
        .boxed()
}

fn response(code: u16, body: Body) -> Response<Body> {
    let mut response = Response::new(body);
    *response.status_mut() = StatusCode::from_u16(code).expect("status");
    response
}
