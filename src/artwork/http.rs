// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! HTTP listener for the kept images: `GET /artwork/{device}/{name}` only. Each connection has
//! one request. The connection is closed after the answer.

use super::ArtworkStore;
use super::store::mime_type;
use crate::logging::RemoteText;
use bytes::Buf;
use log::{debug, warn};
use std::io::{self, Write};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;

/// Longest request head in bytes. A longer head gets 431.
const MAX_HEAD: usize = 4096;

/// Most header fields in a request head. More get 431.
const MAX_HEADERS: usize = 32;

/// Time the Remote may cache an image. A file name always has the same image.
const CACHE_CONTROL: &str = "max-age=86400";

/// Pause after an error of `accept`, so that an error that stays (no free file handles) logs at
/// most once per second.
const ACCEPT_PAUSE: Duration = Duration::from_secs(1);

/// Limits of the listener.
#[derive(Debug, Clone, Copy)]
struct Limits {
    /// Longest time to get the request head.
    read: Duration,
    /// Longest time to write the answer.
    write: Duration,
    /// Most connections at the same time. More wait in the backlog of the system.
    connections: usize,
}

const LIMITS: Limits = Limits {
    read: Duration::from_secs(5),
    write: Duration::from_secs(10),
    connections: 16,
};

/// Answer the requests for the images in `store`. Runs until the future is dropped.
pub async fn serve(listener: TcpListener, store: ArtworkStore) {
    serve_with(listener, store, LIMITS).await;
}

async fn serve_with(listener: TcpListener, store: ArtworkStore, limits: Limits) {
    let permits = Arc::new(Semaphore::new(limits.connections));
    loop {
        // The semaphore is never closed.
        let Ok(permit) = Arc::clone(&permits).acquire_owned().await else {
            return;
        };
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            // The client ended the connection before the accept.
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::ConnectionAborted
                        | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::Interrupted
                ) =>
            {
                debug!("Artwork listener: {e}");
                continue;
            }
            Err(e) => {
                warn!("Artwork listener cannot accept a connection: {e}");
                tokio::time::sleep(ACCEPT_PAUSE).await;
                continue;
            }
        };
        let store = store.clone();
        tokio::spawn(async move {
            if let Err(e) = answer(stream, &store, limits).await {
                debug!("Artwork connection ended: {e}");
            }
            drop(permit);
        });
    }
}

/// Read one request from `stream` and answer it.
async fn answer(mut stream: TcpStream, store: &ArtworkStore, limits: Limits) -> io::Result<()> {
    // The answer is written in one piece.
    let _ = stream.set_nodelay(true);
    let mut buf = [0; MAX_HEAD];
    let len = tokio::time::timeout(limits.read, read_head(&mut stream, &mut buf))
        .await
        .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))??;
    let status = match parse_head(&buf[..len]) {
        // `read_head` stops on a partial head only when the buffer is full.
        Head::Partial => Status::HeadTooLarge,
        Head::Reject(status) => status,
        Head::Get { device, name } => {
            if let Some(data) = store.image(device, name) {
                let mut head = [0; IMAGE_HEAD];
                let head = image_head(&mut head, name, data.len())?;
                // The image is not copied: head and image go out with vectored writes.
                return finish(&mut stream, limits, &mut Buf::chain(head, data)).await;
            }
            debug!(
                "Artwork {}/{} is not kept",
                RemoteText(device),
                RemoteText(name)
            );
            Status::NotFound
        }
    };
    finish(&mut stream, limits, &mut status.head()).await
}

/// Write `reply` within the write limit, then close the sending side.
async fn finish(stream: &mut TcpStream, limits: Limits, reply: &mut impl Buf) -> io::Result<()> {
    let write = async {
        stream.write_all_buf(reply).await?;
        stream.shutdown().await
    };
    tokio::time::timeout(limits.write, write)
        .await
        .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?
}

/// Read until `buf` holds a full request head, an invalid head or [`MAX_HEAD`] bytes. Returns the
/// length read. The end of the stream before that is an error.
async fn read_head(stream: &mut TcpStream, buf: &mut [u8; MAX_HEAD]) -> io::Result<usize> {
    let mut len = 0;
    while len < buf.len() {
        let n = stream.read(&mut buf[len..]).await?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        len += n;
        if !matches!(parse_head(&buf[..len]), Head::Partial) {
            break;
        }
    }
    Ok(len)
}

/// A parsed request head.
#[derive(Debug, PartialEq, Eq)]
enum Head<'a> {
    /// More bytes are needed.
    Partial,
    /// A request for an image. The store is not checked yet.
    Get {
        device: &'a str,
        name: &'a str,
    },
    Reject(Status),
}

/// Parse a request head. A query after the path does not count.
fn parse_head(buf: &[u8]) -> Head<'_> {
    let mut headers = [httparse::EMPTY_HEADER; MAX_HEADERS];
    let mut request = httparse::Request::new(&mut headers);
    match request.parse(buf) {
        Ok(httparse::Status::Partial) => Head::Partial,
        Err(httparse::Error::TooManyHeaders) => Head::Reject(Status::HeadTooLarge),
        Err(_) => Head::Reject(Status::BadRequest),
        Ok(httparse::Status::Complete(_)) => {
            let (Some(method), Some(path)) = (request.method, request.path) else {
                return Head::Reject(Status::BadRequest);
            };
            if method != "GET" {
                return Head::Reject(Status::MethodNotAllowed);
            }
            artwork_path(path).map_or(Head::Reject(Status::NotFound), |(device, name)| Head::Get {
                device,
                name,
            })
        }
    }
}

/// Device and file name from `/artwork/{device}/{name}`. Both must not be empty.
fn artwork_path(path: &str) -> Option<(&str, &str)> {
    let path = path.split_once('?').map_or(path, |(path, _)| path);
    let (device, name) = path.strip_prefix("/artwork/")?.split_once('/')?;
    (!device.is_empty() && !name.is_empty() && !name.contains('/')).then_some((device, name))
}

/// An answer without a body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    BadRequest,
    NotFound,
    MethodNotAllowed,
    HeadTooLarge,
}

impl Status {
    /// The full answer.
    const fn head(self) -> &'static [u8] {
        match self {
            Self::BadRequest => {
                b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            }
            Self::NotFound => {
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            }
            Self::MethodNotAllowed => {
                b"HTTP/1.1 405 Method Not Allowed\r\nAllow: GET\r\nContent-Length: 0\r\n\
                  Connection: close\r\n\r\n"
            }
            Self::HeadTooLarge => {
                b"HTTP/1.1 431 Request Header Fields Too Large\r\nContent-Length: 0\r\n\
                  Connection: close\r\n\r\n"
            }
        }
    }
}

/// Size of the buffer for [`image_head`]. The longest head is 132 bytes.
const IMAGE_HEAD: usize = 160;

/// The head of an answer with an image: the file `name` with `len` bytes.
fn image_head<'a>(buf: &'a mut [u8; IMAGE_HEAD], name: &str, len: usize) -> io::Result<&'a [u8]> {
    let mut rest = &mut buf[..];
    write!(
        rest,
        "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nContent-Length: {len}\r\n\
         Cache-Control: {CACHE_CONTROL}\r\nConnection: close\r\n\r\n",
        mime_type(name)
    )?;
    let end = IMAGE_HEAD - rest.len();
    Ok(&buf[..end])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::WAIT_LIMIT;
    use bytes::Bytes;
    use std::net::{Ipv4Addr, SocketAddr};
    use std::time::Instant;
    use tokio::time::timeout;

    /// Read limit of the test with a slow client.
    const SHORT: Duration = Duration::from_millis(200);

    /// Start a listener on a free local port with `limits`.
    async fn start(store: &ArtworkStore, limits: Limits) -> SocketAddr {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("address");
        tokio::spawn(serve_with(listener, store.clone(), limits));
        addr
    }

    /// Read from `stream` until the listener closes the connection.
    async fn read_all(stream: &mut TcpStream) -> Vec<u8> {
        let mut answer = Vec::new();
        timeout(WAIT_LIMIT, stream.read_to_end(&mut answer))
            .await
            .expect("closed in time")
            .expect("read");
        answer
    }

    /// Connect to `addr`, send `request` and read the answer.
    async fn fetch(addr: SocketAddr, request: &[u8]) -> Vec<u8> {
        let mut stream = TcpStream::connect(addr).await.expect("connect");
        stream.write_all(request).await.expect("write");
        read_all(&mut stream).await
    }

    fn get(path: &str) -> Vec<u8> {
        format!("GET {path} HTTP/1.1\r\nHost: test\r\n\r\n").into_bytes()
    }

    /// The status line of `answer`.
    fn status_line(answer: &[u8]) -> &str {
        let end = answer
            .windows(2)
            .position(|w| w == b"\r\n")
            .unwrap_or(answer.len());
        std::str::from_utf8(&answer[..end]).expect("text")
    }

    #[test]
    fn heads_are_parsed() {
        let get = |path| {
            let request = get(path);
            match parse_head(&request) {
                Head::Get { device, name } => Some((device.to_owned(), name.to_owned())),
                Head::Reject(Status::NotFound) => None,
                other => panic!("{path}: {other:?}"),
            }
        };
        let found = Some(("dev".to_owned(), "a.png".to_owned()));
        assert_eq!(found, get("/artwork/dev/a.png"));
        assert_eq!(found, get("/artwork/dev/a.png?x=1"), "query");
        for path in [
            "/",
            "/artwork",
            "/artwork/",
            "/artwork/dev",
            "/artwork/dev/",
            "/artwork//a.png",
            "/artwork/dev/a/b.png",
            "/artwork/dev/../a.png",
            "/other/dev/a.png",
            "artwork/dev/a.png",
        ] {
            assert_eq!(None, get(path), "{path}");
        }
        assert_eq!(
            Head::Partial,
            parse_head(b"GET /artwork/dev/a.png HTTP/1.1\r\n")
        );
        assert_eq!(Head::Partial, parse_head(b""));
        for method in ["POST", "HEAD", "PUT"] {
            let request = format!("{method} /artwork/dev/a.png HTTP/1.1\r\n\r\n");
            assert_eq!(
                Head::Reject(Status::MethodNotAllowed),
                parse_head(request.as_bytes()),
                "{method}"
            );
        }
        for bad in [
            &b"GET /a HTTP/2.0\r\n\r\n"[..],
            b"\x00\x01\r\n\r\n",
            b"BAD\r\n\r\n",
        ] {
            assert_eq!(Head::Reject(Status::BadRequest), parse_head(bad), "{bad:?}");
        }
        let many = format!(
            "GET / HTTP/1.1\r\n{}\r\n",
            "A: b\r\n".repeat(MAX_HEADERS + 1)
        );
        assert_eq!(
            Head::Reject(Status::HeadTooLarge),
            parse_head(many.as_bytes())
        );
    }

    #[test]
    fn image_head_fits_each_type_and_length() {
        let mut buf = [0; IMAGE_HEAD];
        for name in ["a.jpg", "a.png", "a.heic", "a.webp"] {
            let head = image_head(&mut buf, name, usize::MAX).expect("fits");
            let text = std::str::from_utf8(head).expect("text");
            assert!(text.starts_with("HTTP/1.1 200 OK\r\n"), "{text}");
            assert!(text.ends_with("\r\n\r\n"), "{text}");
        }
        let head = image_head(&mut buf, "a.png", 3).expect("fits");
        assert_eq!(
            &b"HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: 3\r\n\
               Cache-Control: max-age=86400\r\nConnection: close\r\n\r\n"[..],
            head
        );
    }

    /// A kept image is fetched over a real socket, with its type and cache time.
    #[tokio::test]
    async fn kept_image_is_served() {
        let store = ArtworkStore::default();
        let data = Bytes::from(vec![7; 100_000]);
        let name = store.save("dev", "art", Some("image/png"), data.clone());
        let addr = start(&store, LIMITS).await;
        let answer = fetch(addr, &get(&format!("/artwork/dev/{name}"))).await;
        let end = answer
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .expect("head end")
            + 4;
        let head = std::str::from_utf8(&answer[..end]).expect("text");
        assert_eq!("HTTP/1.1 200 OK", status_line(&answer));
        for line in [
            "\r\nContent-Type: image/png\r\n",
            "\r\nContent-Length: 100000\r\n",
            "\r\nCache-Control: max-age=86400\r\n",
            "\r\nConnection: close\r\n",
        ] {
            assert!(head.contains(line), "{head}");
        }
        assert_eq!(&data[..], &answer[end..]);
    }

    #[tokio::test]
    async fn requests_without_a_kept_image_get_an_error() {
        let store = ArtworkStore::default();
        let name = store.save("dev", "art", None, Bytes::from_static(b"jpg"));
        let addr = start(&store, LIMITS).await;
        let not_found = "HTTP/1.1 404 Not Found";
        for (request, status) in [
            (get("/artwork/dev/other.jpg"), not_found),
            (get(&format!("/artwork/other/{name}")), not_found),
            (get(&format!("/artwork/../{name}")), not_found),
            (get(&format!("/artwork/dev/../dev/{name}")), not_found),
            (get("/"), not_found),
            (
                format!("POST /artwork/dev/{name} HTTP/1.1\r\n\r\n").into_bytes(),
                "HTTP/1.1 405 Method Not Allowed",
            ),
            (b"BAD\r\n\r\n".to_vec(), "HTTP/1.1 400 Bad Request"),
            (
                vec![b'a'; MAX_HEAD],
                "HTTP/1.1 431 Request Header Fields Too Large",
            ),
        ] {
            let answer = fetch(addr, &request).await;
            let shown = String::from_utf8_lossy(&request[..request.len().min(60)]);
            assert_eq!(status, status_line(&answer), "{shown:?}");
        }
        let answer = fetch(addr, b"PUT / HTTP/1.1\r\n\r\n").await;
        let text = String::from_utf8(answer).expect("text");
        assert!(text.contains("\r\nAllow: GET\r\n"), "{text}");
    }

    /// A head without an end gets 431 at the limit, also when it comes in parts.
    #[tokio::test]
    async fn too_large_head_in_parts() {
        let store = ArtworkStore::default();
        let addr = start(&store, LIMITS).await;
        let mut head = b"GET /artwork/dev/a.png HTTP/1.1\r\nX: ".to_vec();
        // Exactly the limit: bytes that the listener does not read would reset the connection.
        head.resize(MAX_HEAD, b'y');
        let mut stream = TcpStream::connect(addr).await.expect("connect");
        for part in head.chunks(MAX_HEAD / 4) {
            stream.write_all(part).await.expect("write");
            stream.flush().await.expect("flush");
        }
        let answer = read_all(&mut stream).await;
        assert_eq!(
            "HTTP/1.1 431 Request Header Fields Too Large",
            status_line(&answer)
        );
    }

    /// A client that does not send a full head is closed after the read limit. Then its
    /// connection slot is free again.
    #[tokio::test]
    async fn slow_client_is_closed() {
        let store = ArtworkStore::default();
        let name = store.save("dev", "art", None, Bytes::from_static(b"jpg"));
        let limits = Limits {
            read: SHORT,
            connections: 1,
            ..LIMITS
        };
        let addr = start(&store, limits).await;
        let started = Instant::now();
        let mut slow = TcpStream::connect(addr).await.expect("connect");
        slow.write_all(b"GET /artwork/dev/").await.expect("write");
        // The only slot is taken: this request is answered after the slow client is closed.
        let answer = fetch(addr, &get(&format!("/artwork/dev/{name}"))).await;
        assert_eq!("HTTP/1.1 200 OK", status_line(&answer));
        assert!(started.elapsed() >= SHORT, "{:?}", started.elapsed());
        assert!(read_all(&mut slow).await.is_empty(), "no answer");
    }

    // The `#[proptest]` macro writes paths that the lint finds too long.
    #[allow(unused_qualifications)]
    mod props {
        use super::super::{Head, MAX_HEAD, parse_head};
        use proptest::prelude::*;
        use test_strategy::proptest;

        #[proptest]
        fn parse_head_never_panics(
            #[strategy(prop::collection::vec(any::<u8>(), 0..MAX_HEAD))] head: Vec<u8>,
        ) {
            let _ = parse_head(&head);
        }

        /// Any bytes after the path prefix, with or without the end of the head: no panic, and
        /// a found path has its parts.
        #[proptest]
        fn odd_artwork_paths_never_panic(
            #[strategy(prop::collection::vec(any::<u8>(), 0..64))] rest: Vec<u8>,
            end: bool,
        ) {
            let mut request = b"GET /artwork/".to_vec();
            request.extend_from_slice(&rest);
            if end {
                request.extend_from_slice(b" HTTP/1.1\r\n\r\n");
            }
            if let Head::Get { device, name } = parse_head(&request) {
                prop_assert!(!device.is_empty() && !name.is_empty());
                prop_assert!(!device.contains(['/', '?']) && !name.contains(['/', '?']));
            }
        }

        /// Only a GET of `/artwork/{device}/{name}` is found, with the parts of its path.
        #[proptest]
        fn found_paths_have_their_parts(
            #[strategy("[A-Z]{1,7}")] method: String,
            #[strategy("/(artwork/)?[!-~]{0,40}")] path: String,
        ) {
            let request = format!("{method} {path} HTTP/1.1\r\n\r\n");
            if let Head::Get { device, name } = parse_head(request.as_bytes()) {
                prop_assert_eq!("GET", method);
                prop_assert!(!device.is_empty() && !name.is_empty());
                prop_assert!(!device.contains('/') && !name.contains(['/', '?']));
                let start = format!("/artwork/{device}/{name}");
                prop_assert!(path.starts_with(&start));
                prop_assert!(path.len() == start.len() || path[start.len()..].starts_with('?'));
            }
        }
    }
}
