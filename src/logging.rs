// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Texts from the Remote or the network for log lines and error answers: short, and on one
//! line.
//!
//! `ucr_integration::logging` writes the log. The driver logs with `log`, ratv and
//! `ucr-integration` log with `tracing`.

use std::borrow::Cow;
use std::fmt;

/// Longest [`RemoteText`] in a log line or in an error answer, in characters.
const REMOTE_TEXT_CHARS: usize = 100;
/// Longest text of a [`RemoteError`], in characters. A [`RemoteText`] with a short text before
/// it fits.
const ERROR_TEXT_CHARS: usize = 300;

/// Text from the Remote or the network, for example a found name, for a log line or an error
/// answer. At most [`REMOTE_TEXT_CHARS`]
/// characters of it are written, in quotes. Control characters are escaped, so it stays on one
/// line. An escape is longer than its character. `...` follows a text that was cut.
pub struct RemoteText<'a>(pub &'a str);

impl fmt::Display for RemoteText<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let start = self
            .0
            .char_indices()
            .nth(REMOTE_TEXT_CHARS)
            .map_or(self.0, |(end, _)| &self.0[..end]);
        write!(f, "{start:?}")?;
        if start.len() < self.0.len() {
            f.write_str("...")?;
        }
        Ok(())
    }
}

/// A text that can hold text from the Remote, for a log line or an error answer: an error text,
/// or the data of a message. At most [`ERROR_TEXT_CHARS`] characters of it are written. Control
/// characters and the line separators U+2028 and U+2029 are escaped, so it stays on one line.
/// An escape is longer than its character. `...` follows a text that was cut. The full text is
/// not built first.
pub struct RemoteError<'a, T>(pub &'a T);

impl<T: fmt::Display> fmt::Display for RemoteError<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut line = OneLine {
            out: f,
            left: ERROR_TEXT_CHARS,
            cut: false,
        };
        let result = fmt::Write::write_fmt(&mut line, format_args!("{}", self.0));
        // At the limit the writer returns `Err` to stop the text. This is not a failure.
        if line.cut { f.write_str("...") } else { result }
    }
}

/// True for a character that can break a log line: a control character, or a line or paragraph
/// separator (U+2028, U+2029).
pub const fn breaks_line(c: char) -> bool {
    c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')
}

/// The text that [`RemoteError`] writes for `text`. A text that needs no change is returned
/// without a copy.
pub fn error_text(text: String) -> String {
    if is_one_line(&text, ERROR_TEXT_CHARS) {
        text
    } else {
        RemoteError(&text).to_string()
    }
}

/// Returns `true` if `text` has at most `max_chars` characters and none of them
/// [`breaks_line`].
pub fn is_one_line(text: &str, max_chars: usize) -> bool {
    let mut chars = 0_usize;
    for c in text.chars() {
        chars += 1;
        if chars > max_chars || breaks_line(c) {
            return false;
        }
    }
    true
}

/// `text` without the characters that [`breaks_line`], cut to `max_chars` characters, so that it
/// passes [`is_one_line`]. A text that needs no change is returned without a copy.
pub fn one_line(text: &str, max_chars: usize) -> Cow<'_, str> {
    if is_one_line(text, max_chars) {
        Cow::Borrowed(text)
    } else {
        let kept = text.chars().filter(|c| !breaks_line(*c));
        Cow::Owned(kept.take(max_chars).collect())
    }
}

/// Writes at most `left` characters of the text to `out` and escapes each character that
/// [`breaks_line`].
struct OneLine<'a, 'b> {
    out: &'a mut fmt::Formatter<'b>,
    left: usize,
    /// True if text was left out.
    cut: bool,
}

impl fmt::Write for OneLine<'_, '_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        // Start of the text that is not written yet.
        let mut plain = 0;
        for (at, c) in s.char_indices() {
            if self.left == 0 {
                self.cut = true;
                self.out.write_str(&s[plain..at])?;
                return Err(fmt::Error);
            }
            self.left -= 1;
            if breaks_line(c) {
                self.out.write_str(&s[plain..at])?;
                write!(self.out, "{}", c.escape_default())?;
                plain = at + c.len_utf8();
            }
        }
        self.out.write_str(&s[plain..])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_text_is_short_and_on_one_line() {
        assert_eq!(r#""get_x""#, RemoteText("get_x").to_string());
        assert_eq!(r#""""#, RemoteText("").to_string());
        assert_eq!(
            r#""a\u{2028}b\u{2029}""#,
            RemoteText("a\u{2028}b\u{2029}").to_string()
        );
        assert_eq!(
            r#""a\nb\r\"c\"\u{1b}""#,
            RemoteText("a\nb\r\"c\"\u{1b}").to_string()
        );
        let limit = "\u{e5}".repeat(REMOTE_TEXT_CHARS);
        assert_eq!(format!("\"{limit}\""), RemoteText(&limit).to_string());
        let long = "\u{e5}".repeat(REMOTE_TEXT_CHARS + 1);
        assert_eq!(format!("\"{limit}\"..."), RemoteText(&long).to_string());
    }

    #[test]
    fn remote_error_is_short_and_on_one_line() {
        assert_eq!("", RemoteError(&"").to_string());
        let limit = "\u{e5}".repeat(ERROR_TEXT_CHARS);
        assert_eq!(limit, RemoteError(&limit).to_string());
        // The limit can be in a later part.
        let parts = format_args!("{limit}{}", "\n");
        assert_eq!(format!("{limit}..."), RemoteError(&parts).to_string());
        // A JSON value writes in parts.
        let data = serde_json::json!({ "os": "2.12.0", "api": "0.14.0" });
        assert_eq!(data.to_string(), RemoteError(&data).to_string());
        let long = serde_json::json!({ "os": "x".repeat(1000) });
        assert_eq!(
            format!("{}...", &long.to_string()[..ERROR_TEXT_CHARS]),
            RemoteError(&long).to_string()
        );
    }

    #[test]
    fn error_text_copies_only_a_text_that_changes() {
        let limit = "\u{e5}".repeat(ERROR_TEXT_CHARS);
        let at = limit.as_ptr();
        let out = error_text(limit);
        assert_eq!(at, out.as_ptr());
        assert_eq!(ERROR_TEXT_CHARS, out.chars().count());
        assert_eq!("", error_text(String::new()));
        let long = "\u{e5}".repeat(ERROR_TEXT_CHARS + 1);
        assert_eq!(format!("{out}..."), error_text(long));
    }

    #[test]
    fn one_line_removes_line_breaks_and_cuts() {
        let clean = "Living Room";
        assert!(matches!(one_line(clean, 11), Cow::Borrowed(t) if t == clean));
        assert_eq!("", one_line("", 0));
        assert_eq!("Living", one_line(clean, 6));
        assert_eq!("ab\u{e5}c", one_line("a\nb\u{2028}\u{e5}\u{1b}c\r", 255));
        // The limit counts the characters that stay.
        assert_eq!("ab", one_line("\na\nb\nc", 2));
        assert_eq!("", one_line("\n\u{2029}", 255));
    }

    // The `#[proptest]` macro writes full paths that the lint finds not needed.
    #[allow(unused_qualifications)]
    mod props {
        use super::super::{
            ERROR_TEXT_CHARS, REMOTE_TEXT_CHARS, RemoteError, RemoteText, error_text, is_one_line,
            one_line,
        };
        use proptest::prelude::*;
        use test_strategy::proptest;

        /// A text of up to `max` characters. About one of three is a control character, a
        /// line separator, a quote or a backslash.
        fn text(max: usize) -> impl Strategy<Value = String> {
            let special = prop::sample::select(vec![
                '\n', '\r', '\0', '\u{1b}', '\u{85}', '\u{2028}', '\u{2029}', '"', '\\',
            ]);
            prop::collection::vec(prop_oneof![2 => any::<char>(), 1 => special], 0..=max)
                .prop_map(|chars| chars.into_iter().collect())
        }

        /// True for a character that can break a log line.
        fn breaks(c: char) -> bool {
            c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')
        }

        /// The first [`ERROR_TEXT_CHARS`] characters of `text`, with the escapes of
        /// `RemoteError`.
        fn escaped_start(text: &str) -> String {
            let mut out = String::new();
            for c in text.chars().take(ERROR_TEXT_CHARS) {
                if breaks(c) {
                    out.extend(c.escape_default());
                } else {
                    out.push(c);
                }
            }
            out
        }

        /// The text is written in two parts, so the limit can be in the second part.
        #[proptest]
        fn remote_error_cuts_and_escapes(
            #[strategy(text(250))] a: String,
            #[strategy(text(250))] b: String,
        ) {
            let text = format!("{a}{b}");
            let mut expected = escaped_start(&text);
            if text.chars().count() > ERROR_TEXT_CHARS {
                expected.push_str("...");
            }
            let out = RemoteError(&format_args!("{a}{b}")).to_string();
            prop_assert_eq!(&expected, &out);
            prop_assert!(!out.chars().any(breaks));
        }

        /// A text of up to 400 characters, with or without characters that break a line.
        fn mixed_or_clean() -> impl Strategy<Value = String> {
            prop_oneof![text(400), "[^\\p{Cc}\u{2028}\u{2029}]{0,400}"]
        }

        #[proptest]
        fn error_text_is_the_text_of_remote_error(#[strategy(mixed_or_clean())] text: String) {
            let expected = RemoteError(&text).to_string();
            prop_assert_eq!(expected, error_text(text));
        }

        /// The result is the start of the characters that do not break a line.
        #[proptest]
        fn one_line_gives_one_line(
            #[strategy(mixed_or_clean())] text: String,
            #[strategy(0..500_usize)] max: usize,
        ) {
            let expected: String = text.chars().filter(|c| !breaks(*c)).take(max).collect();
            let out = one_line(&text, max);
            prop_assert_eq!(&expected, &*out);
            prop_assert!(is_one_line(&out, max));
            if is_one_line(&text, max) {
                prop_assert_eq!(text.as_ptr(), out.as_ptr());
            }
        }

        #[proptest]
        fn remote_text_cuts_and_escapes(#[strategy(text(150))] text: String) {
            let start: String = text.chars().take(REMOTE_TEXT_CHARS).collect();
            let mut expected = format!("{start:?}");
            if text.chars().count() > REMOTE_TEXT_CHARS {
                expected.push_str("...");
            }
            let out = RemoteText(&text).to_string();
            prop_assert_eq!(&expected, &out);
            prop_assert!(!out.chars().any(breaks));
        }
    }
}
