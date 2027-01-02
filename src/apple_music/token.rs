// Copyright (c) 2027 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! The two tokens of the Apple Music API, their character check, and the file
//! `apple_music.json` with the developer token.
//!
//! A token is safe in a header value: it has 1 to [`MAX_CHARS`] visible
//! ASCII characters, without `"`, `'`, `<`, `>` and `\`. White space at both ends and a `Bearer `
//! (any case) at the start are removed first, so a token can be pasted with its header name.

use log::warn;
use ratv::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize, Serializer};
use serde_json::{Map, Value};
use std::fmt;
use std::path::Path;
use std::time::Duration;
use ucr_integration::config::{ConfigError, ConfigStore};

/// The file of the developer token in the config folder. It is not part of the backup.
pub const FILE: &str = "apple_music.json";
/// The key of the developer token in [`FILE`].
const KEY: &str = "developer_token";
/// The most characters of a token.
pub const MAX_CHARS: usize = 4096;
/// The issuer of the developer token of the Apple Music web player.
const WEB_PLAYER_ISSUER: &str = "AMPWebPlay";
/// The start of a token that was copied with its header, in any case.
const BEARER: &str = "bearer ";

/// Why a token text is refused. The texts do not contain the token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TokenError {
    #[error("the token is empty")]
    Empty,
    #[error("the token is longer than {MAX_CHARS} characters")]
    TooLong,
    #[error("the token has a character that is not allowed")]
    Character,
}

/// `text` without the white space at both ends and without a `Bearer ` in any case at the
/// start. A text of only white space, or only `Bearer `, gives an empty text.
pub fn trimmed(text: &str) -> &str {
    let text = text.trim_start();
    let text = match text.get(..BEARER.len()) {
        Some(start) if start.eq_ignore_ascii_case(BEARER) => &text[BEARER.len()..],
        _ => text,
    };
    text.trim()
}

/// The [`trimmed`] token of `text`, if it passes the character check.
fn checked(text: &str) -> Result<&str, TokenError> {
    let token = trimmed(text);
    if token.is_empty() {
        return Err(TokenError::Empty);
    }
    if !token.bytes().all(allowed) {
        return Err(TokenError::Character);
    }
    // Only ASCII is left: each character is one byte.
    if token.len() > MAX_CHARS {
        return Err(TokenError::TooLong);
    }
    Ok(token)
}

/// A visible ASCII character other than `"`, `'`, `<`, `>` and `\`.
const fn allowed(b: u8) -> bool {
    matches!(b, b'!'..=b'~') && !matches!(b, b'"' | b'\'' | b'<' | b'>' | b'\\')
}

/// The bytes of the base64url `text` without padding. `None` for another character.
fn base64url(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut bits, mut count) = (0_u32, 0);
    for b in text.bytes() {
        let digit = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => return None,
        };
        bits = (bits << 6) | u32::from(digit);
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push((bits >> count) as u8);
        }
    }
    Some(out)
}

/// The claims of a developer token that the driver reads.
#[derive(Deserialize)]
struct Claims {
    iss: String,
    exp: u64,
}

/// The `MusicKit` developer token of the driver. `Debug` prints `***`.
#[derive(Clone)]
pub struct DeveloperToken(SecretString);

impl DeveloperToken {
    /// The token of `text`, after the trim and the character check.
    pub fn parse(text: &str) -> Result<Self, TokenError> {
        checked(text).map(|token| Self(SecretString::from(token)))
    }

    /// The token, for a header and the file.
    pub fn expose(&self) -> &str {
        self.0.expose_secret()
    }

    /// When the token ends, as the time since 1970, if it is the token of the Apple Music web
    /// player. `None` for each other token. The signature is not checked.
    pub fn web_player_end(&self) -> Option<Duration> {
        let claims = base64url(self.expose().split('.').nth(1)?)?;
        let claims: Claims = serde_json::from_slice(&claims).ok()?;
        (claims.iss == WEB_PLAYER_ISSUER).then(|| Duration::from_secs(claims.exp))
    }
}

impl PartialEq for DeveloperToken {
    fn eq(&self, other: &Self) -> bool {
        self.expose() == other.expose()
    }
}

impl Eq for DeveloperToken {}

impl fmt::Debug for DeveloperToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("***")
    }
}

/// The Music User Token of an Apple TV: the sign-in of a user, for the library. `Debug` prints
/// `***`.
#[derive(Clone)]
pub struct MusicUserToken(SecretString);

impl MusicUserToken {
    /// The token of `text`, after the trim and the character check.
    pub fn parse(text: &str) -> Result<Self, TokenError> {
        checked(text).map(|token| Self(SecretString::from(token)))
    }

    /// The token, for a header and `config.json`.
    pub fn expose(&self) -> &str {
        self.0.expose_secret()
    }
}

impl PartialEq for MusicUserToken {
    fn eq(&self, other: &Self) -> bool {
        self.expose() == other.expose()
    }
}

impl Eq for MusicUserToken {}

impl fmt::Debug for MusicUserToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("***")
    }
}

impl Serialize for MusicUserToken {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.expose())
    }
}

/// The store of [`FILE`] in `dir`.
fn store_in(dir: &Path) -> ConfigStore<Map<String, Value>> {
    ConfigStore::at(dir.join(FILE))
}

/// The developer token in [`FILE`] of `dir`. `None` without the file. A file that cannot be
/// read, that has no text `developer_token`, or whose token fails the check gives `None` and a
/// warning that names the file.
pub async fn load(dir: &Path) -> Option<DeveloperToken> {
    let store = store_in(dir);
    let file = match store.load().await {
        Ok(file) => file?,
        Err(e) => {
            // The error names the file and the place of the problem, not the content.
            warn!("No Apple Music developer token: {e}");
            return None;
        }
    };
    let token = match file.get(KEY) {
        Some(Value::String(text)) => DeveloperToken::parse(text).map_err(|e| e.to_string()),
        _ => Err(format!("no text `{KEY}`")),
    };
    token
        .inspect_err(|e| {
            warn!(
                "No Apple Music developer token: {}: {e}",
                store.path().display()
            );
        })
        .ok()
}

/// Write `token` to [`FILE`] in `dir`, in place of the file that was there.
pub async fn store(dir: &Path, token: &DeveloperToken) -> Result<(), ConfigError> {
    let mut file = Map::with_capacity(1);
    file.insert(KEY.to_owned(), Value::String(token.expose().to_owned()));
    store_in(dir).store(&file).await
}

/// Delete [`FILE`] in `dir`. Does nothing without the file.
pub async fn remove(dir: &Path) -> Result<(), ConfigError> {
    store_in(dir).remove().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config_store::tests::test_dir;
    use crate::test_support::{keep_logs, take_logs};
    use std::fs;

    /// A token of `n` characters.
    fn of_len(n: usize) -> String {
        "a".repeat(n)
    }

    #[test]
    fn debug_hides_the_tokens() {
        let developer = DeveloperToken::parse("eyJ.secret").expect("token");
        let user = MusicUserToken::parse("user-secret").expect("token");
        assert_eq!("***", format!("{developer:?}"));
        assert_eq!("***", format!("{user:?}"));
        assert_eq!("Some(***)", format!("{:?}", Some(user)));
    }

    /// Each character that the check refuses, also at the start, where the trim runs first.
    #[test]
    fn refused_characters() {
        for c in [
            '"', '\'', '<', '>', '\\', ' ', '\t', '\n', '\r', '\0', '\u{7f}', 'é', '\u{a0}',
        ] {
            for text in [format!("ab{c}cd"), format!("{c}ab{c}cd")] {
                assert_eq!(
                    Err(TokenError::Character),
                    checked(&text),
                    "{:?}",
                    text.escape_debug().to_string()
                );
            }
        }
        // A line break inside is refused, not joined.
        assert_eq!(Err(TokenError::Character), checked("abc\ndef"));
    }

    #[test]
    fn every_other_visible_character_passes() {
        let all: String = (b'!'..=b'~')
            .map(char::from)
            .filter(|c| !"\"'<>\\".contains(*c))
            .collect();
        assert_eq!(Ok(all.as_str()), checked(&all));
    }

    #[test]
    fn white_space_and_bearer_are_removed() {
        for (text, token) in [
            (" \t tok.en\r\n", "tok.en"),
            ("Bearer tok", "tok"),
            ("bearer tok", "tok"),
            ("BEARER tok", "tok"),
            ("  Bearer   tok  ", "tok"),
            // Only the first one is removed.
            ("Bearer Bearer tok", "Bearer tok"),
            // Without the space it is part of the token.
            ("Bearertok", "Bearertok"),
        ] {
            assert_eq!(token, trimmed(text), "{text:?}");
        }
        // `Bearer tok` after the trim has a space inside.
        assert_eq!(Err(TokenError::Character), checked("Bearer Bearer tok"));
        assert_eq!(
            "tok",
            MusicUserToken::parse(" Bearer tok\n")
                .expect("token")
                .expose()
        );
    }

    #[test]
    fn empty_texts() {
        for text in ["", " ", "\n\t", "Bearer ", " bearer  \n"] {
            assert_eq!("", trimmed(text), "{text:?}");
            assert_eq!(Err(TokenError::Empty), checked(text), "{text:?}");
        }
    }

    #[test]
    fn length_limit() {
        let longest = of_len(MAX_CHARS);
        assert_eq!(Ok(longest.as_str()), checked(&longest));
        assert_eq!(Err(TokenError::TooLong), checked(&of_len(MAX_CHARS + 1)));
        // The white space does not count.
        assert_eq!(Ok(longest.as_str()), checked(&format!(" {longest}\n")));
        assert_eq!(Ok("a"), checked("a"));
    }

    #[tokio::test]
    async fn missing_file_gives_no_token_without_a_warning() {
        let dir = test_dir("am-token-missing");
        keep_logs();
        assert_eq!(None, load(&dir).await);
        assert_eq!(Vec::<(log::Level, String)>::new(), take_logs());
        fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[tokio::test]
    async fn round_trip() {
        let dir = test_dir("am-token-round-trip");
        let token = DeveloperToken::parse("eyJhbGciOi.payload.sig-_").expect("token");
        store(&dir, &token).await.expect("store");
        let file: Value =
            serde_json::from_slice(&fs::read(dir.join(FILE)).expect("read")).expect("json");
        assert_eq!(
            serde_json::json!({ "developer_token": "eyJhbGciOi.payload.sig-_" }),
            file
        );
        assert_eq!(Some(token), load(&dir).await);
        remove(&dir).await.expect("remove");
        assert!(!dir.join(FILE).exists());
        assert_eq!(None, load(&dir).await);
        // A second remove finds no file.
        remove(&dir).await.expect("remove again");
        fs::remove_dir_all(&dir).expect("cleanup");
    }

    /// A file whose token has white space at the end gives the token without it.
    #[tokio::test]
    async fn a_stored_token_is_trimmed() {
        let dir = test_dir("am-token-trim");
        fs::write(dir.join(FILE), br#"{"developer_token": " tok\n"}"#).expect("write");
        assert_eq!(
            Some("tok"),
            load(&dir).await.as_ref().map(DeveloperToken::expose)
        );
        fs::remove_dir_all(&dir).expect("cleanup");
    }

    /// Each file that gives no token warns with the name of the file, and never has the token
    /// in the warning. The last one has the keys of the file of the same name that the Python
    /// driver writes.
    #[tokio::test]
    async fn unusable_files_warn_with_the_file_name() {
        let dir = test_dir("am-token-broken");
        keep_logs();
        for content in [
            "{\"developer_token\": ",
            "[]",
            r#"{"developer_token": 12}"#,
            r#"{"developer_token": "secret<"}"#,
            r#"{"developer_token": ""}"#,
            r#"{"token": "secret", "storefront": "us"}"#,
        ] {
            fs::write(dir.join(FILE), content).expect("write");
            assert_eq!(None, load(&dir).await, "{content}");
            let logs = take_logs();
            assert_eq!(1, logs.len(), "{content}: {logs:?}");
            let (level, line) = &logs[0];
            assert_eq!(log::Level::Warn, *level, "{content}");
            assert!(line.contains(FILE), "{content}: {line}");
            assert!(!line.contains("secret"), "{content}: {line}");
        }
        fs::remove_dir_all(&dir).expect("cleanup");
    }
}
