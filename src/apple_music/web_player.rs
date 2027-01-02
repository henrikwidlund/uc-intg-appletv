// Copyright (c) 2027 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! The developer token of the Apple Music web player, for a user without an Apple Developer
//! account.
//!
//! A script of the web player has a developer token that is the same for each visitor. It gives
//! access to the catalog, and to no data of a user. Apple renews it with new releases of the web
//! player. This is no official interface: it can stop to work when Apple changes the web player.
//!
//! The token is stored like an entered developer token. Its issuer tells the two apart, see
//! [`DeveloperToken::web_player_end`]. [`keep_fresh`] replaces it before it ends.

use super::api::{Api, WEB_PLAYER_URL};
use super::token::{self, DeveloperToken};
use log::{info, warn};
use reqwest::header::LOCATION;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::watch;
use tokio::time::Instant;

/// Time limit for the load of the page and the scripts. A script has some megabytes.
const LOAD_TIMEOUT: Duration = Duration::from_secs(30);
/// The most bytes of the page or a script.
const MAX_BODY: usize = 16 * 1024 * 1024;
/// The most redirects of a request, for example to the page of the country.
const MAX_REDIRECTS: usize = 3;
/// The most scripts that are searched.
const MAX_SCRIPTS: usize = 5;
/// A token is replaced when it ends within this time.
const RENEW_BEFORE: Duration = Duration::from_hours(24);
/// The shortest time between two loads of [`keep_fresh`].
const RETRY: Duration = Duration::from_mins(5);
/// The longest wait of [`keep_fresh`]: the clock of a wait can stand still in standby.
const LOOK: Duration = Duration::from_hours(1);
/// The start of a JWT.
const JWT_START: &str = "eyJ";
/// The folder of the scripts.
const ASSETS: &str = "/assets/";

/// Why no token was loaded. The texts have no token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum LoadError {
    #[error("the web player could not be reached")]
    Unreachable,
    #[error("the web player did not answer in time")]
    Timeout,
    #[error("the web player answered {0}")]
    Status(u16),
    #[error("the answer of the web player cannot be used")]
    Unreadable,
    #[error("the web player has no developer token")]
    NoToken,
}

/// The time since 1970.
fn now() -> Duration {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
}

/// The token of the web player in `script` that ends last, and not before `now`.
fn find_token(script: &str, now: Duration) -> Option<DeveloperToken> {
    script
        .match_indices(JWT_START)
        .filter_map(|(at, _)| {
            let rest = &script[at..];
            let end = rest
                .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')))
                .unwrap_or(rest.len());
            let token = DeveloperToken::parse(&rest[..end]).ok()?;
            let ends = token.web_player_end().filter(|ends| *ends > now)?;
            Some((ends, token))
        })
        .max_by_key(|(ends, _)| *ends)
        .map(|(_, token)| token)
}

/// The paths of the scripts of `page`, without duplicates, the most likely one first.
fn scripts(page: &str) -> Vec<&str> {
    let mut seen = HashSet::new();
    let mut paths: Vec<&str> = page
        .match_indices(ASSETS)
        .filter_map(|(at, _)| {
            // Only a path of the web player itself, not one of another host.
            let before = page[..at]
                .strip_suffix(WEB_PLAYER_URL)
                .unwrap_or(&page[..at]);
            if !before.ends_with(['"', '\'', '(']) {
                return None;
            }
            let rest = &page[at..];
            let path = &rest[..rest.find(['"', '\'', ')'])?];
            let plain = path
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._~/-".contains(&b));
            (plain
                && path.rsplit_once('.').is_some_and(|(_, ext)| ext == "js")
                && seen.insert(path))
            .then_some(path)
        })
        .collect();
    paths.sort_by_key(|path| !path.contains("/index"));
    paths.truncate(MAX_SCRIPTS);
    paths
}

/// The text at `path` of the web player. It follows only redirects to the web player.
async fn text(api: &Api, path: &str) -> Result<String, LoadError> {
    let failed = |e: reqwest::Error| {
        if e.is_timeout() {
            LoadError::Timeout
        } else {
            LoadError::Unreachable
        }
    };
    let mut path = path.to_owned();
    for _ in 0..=MAX_REDIRECTS {
        let url = format!("{}{path}", api.web_player());
        let request = api.client().get(url).timeout(LOAD_TIMEOUT);
        let mut response = request.send().await.map_err(failed)?;
        let status = response.status();
        if status.is_redirection() {
            let to = response
                .headers()
                .get(LOCATION)
                .and_then(|to| to.to_str().ok())
                .map(|to| to.strip_prefix(api.web_player()).unwrap_or(to))
                .filter(|to| to.starts_with('/') && !to.starts_with("//"))
                .ok_or(LoadError::Unreadable)?;
            to.clone_into(&mut path);
            continue;
        }
        if !status.is_success() {
            return Err(LoadError::Status(status.as_u16()));
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(failed)? {
            if body.len() + chunk.len() > MAX_BODY {
                return Err(LoadError::Unreadable);
            }
            body.extend_from_slice(&chunk);
        }
        return String::from_utf8(body).map_err(|_| LoadError::Unreadable);
    }
    Err(LoadError::Unreadable)
}

/// Load the developer token of the web player, within [`LOAD_TIMEOUT`]. No token is sent.
pub async fn load(api: &Api) -> Result<DeveloperToken, LoadError> {
    let search = async {
        let page = text(api, "/").await?;
        if let Some(token) = find_token(&page, now()) {
            return Ok(token);
        }
        for path in scripts(&page) {
            if let Some(token) = find_token(&text(api, path).await?, now()) {
                return Ok(token);
            }
        }
        Err(LoadError::NoToken)
    };
    tokio::time::timeout(LOAD_TIMEOUT, search)
        .await
        .unwrap_or(Err(LoadError::Timeout))
}

/// The stored developer token of `dir` and its changes. With an HTTPS client, a task keeps a
/// token of the web player fresh, see [`keep_fresh`].
pub async fn open(
    api: Option<&Api>,
    dir: &Path,
) -> (
    watch::Sender<Option<DeveloperToken>>,
    watch::Receiver<Option<DeveloperToken>>,
) {
    let (tokens, changes) = watch::channel(token::load(dir).await);
    if let Some(api) = api {
        tokio::spawn(keep_fresh(api.clone(), dir.to_owned(), tokens.clone()));
    }
    (tokens, changes)
}

/// Replace the stored token of the web player before it ends, and when Apple refuses it. While
/// another token or none is stored, it does nothing. It runs until the driver stops.
pub async fn keep_fresh(api: Api, dir: PathBuf, tokens: watch::Sender<Option<DeveloperToken>>) {
    let mut changes = tokens.subscribe();
    let mut loaded: Option<Instant> = None;
    loop {
        let old = changes.borrow_and_update().clone();
        let Some((old, ends)) = old.and_then(|t| t.web_player_end().map(|ends| (t, ends))) else {
            if changes.changed().await.is_err() {
                return;
            }
            continue;
        };
        let left = ends.saturating_sub(now() + RENEW_BEFORE);
        if !left.is_zero() {
            tokio::select! {
                ended = changes.changed() => {
                    if ended.is_err() {
                        return;
                    }
                    continue;
                }
                () = tokio::time::sleep(left.min(LOOK)) => continue,
                () = api.refused() => {}
            }
        }
        if let Some(at) = loaded {
            tokio::time::sleep_until(at + RETRY).await;
        }
        loaded = Some(Instant::now());
        match load(&api).await {
            Ok(new) => {
                // The setup writes the token under the same lock.
                let _writes = api.lock_token().await;
                if tokens.borrow().as_ref() != Some(&old) || new == old {
                    continue;
                }
                if let Err(e) = token::store(&dir, &new).await {
                    warn!("The Apple Music web player token cannot be stored: {e}");
                }
                tokens.send_replace(Some(new));
                info!("The Apple Music web player token is renewed");
            }
            Err(e) => warn!("The Apple Music web player token is not renewed: {e}"),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::apple_music::fake::{FakeApple, Reply};
    use crate::config_store::tests::test_dir;
    use crate::test_support::WAIT_LIMIT;

    /// Base64url of `text` without padding.
    fn encode(text: &str) -> String {
        const DIGITS: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut out = String::new();
        for chunk in text.as_bytes().chunks(3) {
            let n = chunk
                .iter()
                .chain([0, 0].iter())
                .take(3)
                .fold(0_usize, |n, b| n << 8 | usize::from(*b));
            for i in 0..=chunk.len() {
                out.push(char::from(DIGITS[n >> (18 - 6 * i) & 63]));
            }
        }
        out
    }

    /// A token of `issuer` that ends at `ends`.
    fn jwt(issuer: &str, ends: Duration) -> String {
        let claims = format!(r#"{{"iss":"{issuer}","exp":{}}}"#, ends.as_secs());
        format!("{}.{}.sig-_", encode(r#"{"alg":"ES256"}"#), encode(&claims))
    }

    /// A token of the web player that ends in `days` days.
    pub(crate) fn web_token(days: u64) -> String {
        jwt("AMPWebPlay", now() + Duration::from_hours(24 * days))
    }

    /// The answer of a fake web player at `path`, whose script has `token`.
    pub(crate) fn web_player(path: &str, token: &str) -> Option<Reply> {
        match path {
            "/" => Some(Reply::Redirect("/us/new")),
            "/us/new" => Some(Reply::Text(
                r#"<script src="/assets/a.js"></script><script src="/assets/index~1.js">"#.into(),
            )),
            "/assets/index~1.js" => Some(Reply::Text(format!("x=\"{token}\";"))),
            _ => None,
        }
    }

    #[test]
    fn finds_the_web_player_token_that_ends_last() {
        let other = jwt("OTHER", now() + Duration::from_hours(9000));
        let (first, last, old) = (web_token(3), web_token(9), jwt("AMPWebPlay", now() / 2));
        let script = format!("a=\"{other}\",b=\"{first}\",c='{last}',d=\"{old}\",e=\"eyJ.é\"");
        let found = find_token(&script, now()).expect("a token");
        assert_eq!(last, found.expose());
        assert_eq!(None, find_token(&format!("\"{other}\" \"{old}\""), now()));
    }

    #[test]
    fn finds_the_scripts_of_the_web_player_only() {
        let page = r#""/assets/a.js" "/assets/a.js" '/assets/b.css' "https://music.apple.com/assets/index~x.js"
            "https://example.com/assets/index.js" "/assets/a b.js" (/assets/c.js)"#;
        assert_eq!(
            vec!["/assets/index~x.js", "/assets/a.js", "/assets/c.js"],
            scripts(page)
        );
    }

    #[tokio::test]
    async fn loads_the_token_without_sending_one() {
        let token = web_token(40);
        let answer = token.clone();
        let fake =
            FakeApple::start(move |p| web_player(p, &answer).unwrap_or(Reply::Status(404))).await;
        assert_eq!(token, load(&fake.api()).await.expect("a token").expose());
        let seen = fake.take();
        assert_eq!(3, seen.len(), "{seen:?}");
        assert!(
            seen.iter()
                .all(|s| s.authorization.is_none() && s.user_token.is_none())
        );
    }

    #[tokio::test]
    async fn load_errors() {
        for (reply, error) in [
            (Reply::Status(500), LoadError::Status(500)),
            (
                Reply::Redirect("https://example.com/"),
                LoadError::Unreadable,
            ),
            (Reply::Redirect("//example.com/"), LoadError::Unreadable),
            // A redirect without an end.
            (Reply::Redirect("/"), LoadError::Unreadable),
            (Reply::Broken, LoadError::Unreachable),
            (Reply::Text("no script".into()), LoadError::NoToken),
        ] {
            let fake = FakeApple::start(move |_| reply.clone()).await;
            assert_eq!(Some(error), load(&fake.api()).await.err());
        }
    }

    /// Runs [`keep_fresh`] from the token `old` with a web player that has `new`. Returns the
    /// token after the first change, or `None` without a change within `limit`.
    async fn renewed(
        name: &str,
        old: &str,
        new: &str,
        refuse: bool,
        limit: Duration,
    ) -> Option<String> {
        let answer = new.to_owned();
        let fake =
            FakeApple::start(move |p| web_player(p, &answer).unwrap_or(Reply::Status(404))).await;
        let dir = test_dir(name);
        let api = fake.api();
        let (tokens, mut changes) =
            watch::channel(Some(DeveloperToken::parse(old).expect("token")));
        let task = tokio::spawn(keep_fresh(api.clone(), dir.clone(), tokens.clone()));
        if refuse {
            api.token_refused();
        }
        // Own limit: the caller gives it, `WAIT_LIMIT` when it expects a change.
        let result = tokio::time::timeout(limit, changes.changed()).await;
        task.abort();
        let token = changes.borrow().as_ref().map(|t| t.expose().to_owned());
        let stored = token::load(&dir).await.map(|t| t.expose().to_owned());
        std::fs::remove_dir_all(&dir).expect("cleanup");
        result.ok()?.expect("a sender");
        assert_eq!(token, stored);
        token
    }

    #[tokio::test]
    async fn a_token_is_renewed_before_its_end_or_when_refused() {
        let new = web_token(50);
        let ending = jwt("AMPWebPlay", now() + Duration::from_hours(2));
        let fresh = web_token(30);
        // Own limit: nothing may change in this time.
        let quiet = Duration::from_millis(300);
        let (a, b, c, d) = tokio::join!(
            renewed("am-web-ending", &ending, &new, false, WAIT_LIMIT),
            renewed("am-web-refused", &fresh, &new, true, WAIT_LIMIT),
            renewed("am-web-fresh", &fresh, &new, false, quiet),
            // An own developer token is never replaced.
            renewed("am-web-own", "own-token", &new, true, quiet),
        );
        assert_eq!((Some(new.clone()), Some(new), None, None), (a, b, c, d));
    }

    /// The real web player and the real catalog.
    #[tokio::test]
    #[ignore = "needs the network"]
    async fn live_catalog() {
        use crate::apple_music::api::{self, Auth, List, Storefront};
        use crate::apple_music::ids::TopFolder;

        let api = crate::apple_music::api_of(api::client()).expect("client");
        let auth = Auth {
            developer: load(&api).await.expect("the web player token"),
            user: None,
        };
        let list = List::Chart(TopFolder::Albums);
        let request = list.request(Storefront::parse("fr"), 0, 5);
        // Own limit: the deadline of the driver for a real answer.
        let deadline = Instant::now() + api::DEADLINE;
        let body = api
            .get(&request, &auth, deadline)
            .await
            .expect("an answer")
            .expect("a body");
        let page = api::page(list, &body).expect("a page");
        assert_eq!(5, page.resources.len());
    }
}
