// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Logger with a debug log that can be turned on and off while the driver runs.
//!
//! A user cannot set environment variables on the Remote, so the debug log is a setup option.
//! Where `RUST_LOG` can be set, for example on a computer, it overrides the option. An empty
//! `RUST_LOG` counts as not set.
//!
//! ratv and ucr-integration log with `tracing`. The driver and other crates log with `log`:
//! [`LogTracer`] forwards these records to the same subscriber.
//!
//! Line layout: `[<UTC time with ms> <level> <target>] <message> <fields> <spans>`, for example
//! `[2026-11-26T22:04:31.442Z DEBUG ratv::mrp] connected
//! session{protocol="apple tv" id=1}:session{protocol="mrp" id=3 addr=192.168.1.20:49152}`
//! (one line). Nested spans are joined with `:`.
//! The spans come after the message, so that a search for `] <message>` still finds the line.
//! On Linux, when stderr goes to the systemd journal, a priority prefix such as `<4>` comes first,
//! the time has no date and the line has no `<level>`: `<4>[22:04:31.442Z <target>] ...`. The
//! journal has the date and the level of each entry. Each line break or NUL in the message, fields
//! or spans becomes a space.

use jiff::Timestamp;
use std::fmt;
use std::sync::OnceLock;
use tracing::{Event, Level, Subscriber};
use tracing_log::{AsLog, LogTracer, NormalizeEvent};
use tracing_subscriber::filter::{EnvFilter, LevelFilter};
use tracing_subscriber::fmt::format::{DefaultFields, Writer};
use tracing_subscriber::fmt::{FmtContext, FormatEvent, FormatFields, FormattedFields, MakeWriter};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::registry::{LookupSpan, Registry};
use tracing_subscriber::reload;

/// Log filter without the debug log.
const DEFAULT_FILTER: &str = "info";
/// Log filter of the debug log. A name matches each module that starts with it, so `ratv` also
/// covers the other ratv crates.
const DEBUG_FILTER: &str = "info,uc_intg_appletv=debug,ratv=debug,ucr_integration=debug";
/// Filter part for the messages that `ucr-integration` traces when `UC_API_MSG_TRACING` is `in`,
/// `out` or `all`.
const MSG_TRACING_FILTER: &str = "ucr_integration::msg=debug";
/// Which messages `ucr-integration` traces: `in`, `out` or `all`.
const ENV_API_MSG_TRACING: &str = "UC_API_MSG_TRACING";

/// Switch of the log filter. `None` if `RUST_LOG` sets the filter.
static FILTER: OnceLock<Option<reload::Handle<EnvFilter, Registry>>> = OnceLock::new();
/// `UC_API_MSG_TRACING` is `in`, `out` or `all`: the filter of the setup option lets the traced
/// messages through.
static MSG_TRACING: OnceLock<bool> = OnceLock::new();

/// Start the logger. Call it once, before anything is logged.
pub fn init(debug: bool) {
    let rust_log = rust_log_filter(std::env::var("RUST_LOG").ok().as_deref());
    let tracing = *MSG_TRACING.get_or_init(|| {
        std::env::var(ENV_API_MSG_TRACING).is_ok_and(|v| matches!(v.as_str(), "in" | "out" | "all"))
    });
    let uses_rust_log = rust_log.is_some();
    let filter = rust_log.unwrap_or_else(|| option_filter(debug, tracing));
    let (filter, handle) = reload::Layer::new(filter);
    let subscriber = Registry::default()
        .with(filter)
        .with(fmt_layer(journal_stream(), std::io::stderr));
    if tracing::subscriber::set_global_default(subscriber).is_err() {
        return;
    }
    let _ = FILTER.set((!uses_rust_log).then_some(handle));
    let _ = LogTracer::builder()
        .with_max_level(LevelFilter::current().as_log())
        .init();
}

/// Turn the debug log on or off. Does nothing if `RUST_LOG` sets the filter.
pub fn set_debug(on: bool) {
    let tracing = MSG_TRACING.get().copied().unwrap_or_default();
    if let Some(Some(handle)) = FILTER.get()
        && handle.reload(option_filter(on, tracing)).is_ok()
    {
        log::set_max_level(LevelFilter::current().as_log());
    }
}

/// Returns `true` if `RUST_LOG` sets the log filter.
pub fn rust_log_sets_filter() -> bool {
    FILTER.get().is_some_and(Option::is_none)
}

/// The filter of the setup option. With `msg_tracing`, the messages that `ucr-integration` traces
/// are logged too.
fn option_filter(debug: bool, msg_tracing: bool) -> EnvFilter {
    let filter = if debug { DEBUG_FILTER } else { DEFAULT_FILTER };
    let filter = EnvFilter::builder().with_regex(false).parse_lossy(filter);
    if msg_tracing {
        // A valid directive: the parse cannot fail.
        match MSG_TRACING_FILTER.parse() {
            Ok(directive) => filter.add_directive(directive),
            Err(_) => filter,
        }
    } else {
        filter
    }
}

/// The filter of the value of `RUST_LOG`, see [`env_filter_of`]. `None` if `RUST_LOG` is not set
/// or empty.
fn rust_log_filter(value: Option<&str>) -> Option<EnvFilter> {
    value.filter(|v| !v.is_empty()).map(env_filter_of)
}

/// The filter of `RUST_LOG`. Bad parts are left out, and each one gives a message on stderr.
/// Without a valid part only errors are logged.
fn env_filter_of(rust_log: &str) -> EnvFilter {
    EnvFilter::builder()
        .with_regex(false)
        .with_default_directive(LevelFilter::ERROR.into())
        .parse_lossy(rust_log)
}

/// Returns `true` if stderr goes to the systemd journal: `JOURNAL_STREAM` names the device and
/// inode of stderr. A child process can get the variable with another stderr.
#[cfg(target_os = "linux")]
fn journal_stream() -> bool {
    use std::os::fd::AsFd;
    use std::os::unix::fs::MetadataExt;

    let Some(value) = std::env::var_os("JOURNAL_STREAM") else {
        return false;
    };
    let Some(value) = value.to_str() else {
        return false;
    };
    let Ok(fd) = std::io::stderr().as_fd().try_clone_to_owned() else {
        return false;
    };
    std::fs::File::from(fd)
        .metadata()
        .is_ok_and(|meta| same_stream(value, meta.dev(), meta.ino()))
}

/// Returns `true` if `value` (`<dev>:<ino>` from `JOURNAL_STREAM`) names this device and inode.
#[cfg(any(target_os = "linux", test))]
fn same_stream(value: &str, dev: u64, ino: u64) -> bool {
    value.split_once(':').is_some_and(|(d, i)| {
        d.parse::<u64>().is_ok_and(|d| d == dev) && i.parse::<u64>().is_ok_and(|i| i == ino)
    })
}

/// Returns `true` if the output goes to the systemd journal.
#[cfg(not(target_os = "linux"))]
const fn journal_stream() -> bool {
    false
}

/// The fmt layer that writes lines with [`LineFormat`] to `writer`.
fn fmt_layer<S, W>(
    journal: bool,
    writer: W,
) -> tracing_subscriber::fmt::Layer<S, DefaultFields, LineFormat, W>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    W: for<'w> MakeWriter<'w> + 'static,
{
    tracing_subscriber::fmt::layer()
        .event_format(LineFormat { journal })
        .with_writer(writer)
}

/// The sd-daemon priority prefix of a line for the journal. The log export of the Remote leaves
/// out the debug priority `<7>`, so info lines get the notice priority `<5>` and debug and trace
/// lines get the info priority `<6>`.
const fn priority_prefix(level: Level) -> &'static str {
    match level {
        Level::ERROR => "<3>",
        Level::WARN => "<4>",
        Level::INFO => "<5>",
        Level::DEBUG | Level::TRACE => "<6>",
    }
}

/// The level name, padded to 5 characters.
const fn level_name(level: Level) -> &'static str {
    match level {
        Level::ERROR => "ERROR",
        Level::WARN => "WARN ",
        Level::INFO => "INFO ",
        Level::DEBUG => "DEBUG",
        Level::TRACE => "TRACE",
    }
}

/// Shows the UTC time of day with milliseconds, for example `22:04:31.442Z`.
struct TimeOfDay(Timestamp);

impl fmt::Display for TimeOfDay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const MS_PER_DAY: i64 = 86_400_000;
        let ms = self.0.as_millisecond().rem_euclid(MS_PER_DAY);
        let (seconds, ms) = (ms / 1000, ms % 1000);
        let (minutes, seconds) = (seconds / 60, seconds % 60);
        let (hours, minutes) = (minutes / 60, minutes % 60);
        write!(f, "{hours:02}:{minutes:02}:{seconds:02}.{ms:03}Z")
    }
}

/// Writes the lines in the layout of the module docs.
struct LineFormat {
    /// Write for the journal: a priority prefix first, the time without the date, no level name,
    /// and no line breaks in the body.
    journal: bool,
}

impl<S, N> FormatEvent<S, N> for LineFormat
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    N: for<'a> FormatFields<'a> + 'static,
{
    fn format_event(
        &self,
        ctx: &FmtContext<'_, S, N>,
        mut writer: Writer<'_>,
        event: &Event<'_>,
    ) -> fmt::Result {
        // A record of the `log` crate has its real target in its fields.
        let normalized = event.normalized_metadata();
        let meta = normalized.as_ref().unwrap_or_else(|| event.metadata());
        let level = *meta.level();
        let now = Timestamp::now();
        let target = meta.target();
        if self.journal {
            // The priority prefix is the level of the entry.
            let prefix = priority_prefix(level);
            let time = TimeOfDay(now);
            write!(writer, "{prefix}[{time} {target}] ")?;
            // The journal makes a new entry for each line. `Writer::new` has the flags of this
            // layer: no ANSI colors, ANSI escapes in the message made safe.
            debug_assert!(!writer.has_ansi_escapes() && writer.sanitizes_ansi_escapes());
            let mut joined = JoinLines(writer.by_ref());
            write_body(ctx, Writer::new(&mut joined), event)?;
        } else {
            write!(writer, "[{now:.3} {} {target}] ", level_name(level))?;
            write_body(ctx, writer.by_ref(), event)?;
        }
        writeln!(writer)
    }
}

/// Write the message, the fields and the spans of `event`.
fn write_body<S, N>(
    ctx: &FmtContext<'_, S, N>,
    mut writer: Writer<'_>,
    event: &Event<'_>,
) -> fmt::Result
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    N: for<'a> FormatFields<'a> + 'static,
{
    ctx.format_fields(writer.by_ref(), event)?;
    if let Some(scope) = ctx.event_scope() {
        let mut separator = ' ';
        for span in scope.from_root() {
            write!(writer, "{separator}{}", span.name())?;
            separator = ':';
            if let Some(fields) = span.extensions().get::<FormattedFields<N>>()
                && !fields.is_empty()
            {
                write!(writer, "{{{fields}}}")?;
            }
        }
    }
    Ok(())
}

/// Writes the text with a space for each line break (`\n` or `\r`) and each NUL. The journal
/// starts a new entry at each `\n` and NUL. A `\r` breaks the line in log viewers.
struct JoinLines<W>(W);

impl<W: fmt::Write> fmt::Write for JoinLines<W> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let mut rest = s;
        // These bytes are ASCII, so `i` and `i + 1` are char boundaries.
        while let Some(i) = rest
            .bytes()
            .position(|b| matches!(b, b'\n' | b'\r' | b'\0'))
        {
            self.0.write_str(&rest[..i])?;
            self.0.write_char(' ')?;
            rest = &rest[i + 1..];
        }
        self.0.write_str(rest)
    }
}

/// Longest text from the Remote in a log line or in an error answer, in characters.
const REMOTE_TEXT_CHARS: usize = 100;
/// Longest text of a [`RemoteError`], in characters. A [`RemoteText`] with a short text before
/// it fits.
const ERROR_TEXT_CHARS: usize = 300;

/// Text from the Remote for a log line or an error answer. At most [`REMOTE_TEXT_CHARS`]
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
    use log::Log;
    use std::io;
    use std::sync::{Arc, Mutex};

    /// Keeps the written lines.
    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<u8>>>);

    impl io::Write for Capture {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().expect("lock").extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Capture {
        fn lines(&self) -> Vec<String> {
            let bytes = self.0.lock().expect("lock").clone();
            String::from_utf8(bytes)
                .expect("UTF-8")
                .lines()
                .map(str::to_owned)
                .collect()
        }
    }

    fn subscriber(
        filter: EnvFilter,
        journal: bool,
    ) -> (impl Subscriber + Send + Sync + 'static, Capture) {
        let capture = Capture::default();
        let writer = capture.clone();
        let subscriber = Registry::default()
            .with(filter)
            .with(fmt_layer(journal, move || writer.clone()));
        (subscriber, capture)
    }

    /// Splits a line into the time and the rest. Checks the time layout.
    fn split_time(line: &str) -> (&str, &str) {
        let rest = line.strip_prefix('[').expect("starts with [");
        let (time, rest) = rest.split_once(' ').expect("time");
        assert_eq!(24, time.len(), "{time}");
        assert!(time.ends_with('Z') && time.as_bytes()[19] == b'.', "{time}");
        assert!(time.parse::<Timestamp>().is_ok(), "{time}");
        (time, rest)
    }

    #[test]
    fn line_layout_for_remote_sim() {
        let (sub, capture) = subscriber(option_filter(true, false), false);
        tracing::subscriber::with_default(sub, || {
            tracing::info!(target: "uc_intg_appletv::device::actor", "[A] connected in 20 ms");
            tracing::warn!(target: "uc_intg_appletv", "careful");
            tracing::error!(target: "uc_intg_appletv", "broken");
            tracing::debug!(target: "uc_intg_appletv", "detail");
        });
        let lines = capture.lines();
        let rests: Vec<&str> = lines.iter().map(|l| split_time(l).1).collect();
        // The remote-sim tool splits `[<time> <level> <target>]` at spaces to read the level and
        // the target, so spaces must separate them.
        assert_eq!(
            vec![
                "INFO  uc_intg_appletv::device::actor] [A] connected in 20 ms",
                "WARN  uc_intg_appletv] careful",
                "ERROR uc_intg_appletv] broken",
                "DEBUG uc_intg_appletv] detail",
            ],
            rests
        );
    }

    #[test]
    fn span_context_follows_the_message() {
        let (sub, capture) = subscriber(option_filter(true, false), false);
        tracing::subscriber::with_default(sub, || {
            let addr = "10.0.0.1:49152";
            let id = 1_u32;
            let span = tracing::error_span!(
                target: "ratv::log",
                "session",
                protocol = "mrp",
                id,
                addr = %addr
            );
            let _entered = span.enter();
            tracing::debug!(target: "ratv::mrp", addr = %addr, "connected");
            let inner = tracing::error_span!(target: "ratv", "inner");
            inner.in_scope(|| tracing::info!(target: "ratv", "deep"));
        });
        let lines = capture.lines();
        let rests: Vec<&str> = lines.iter().map(|l| split_time(l).1).collect();
        // No line for the span itself.
        assert_eq!(
            vec![
                "DEBUG ratv::mrp] connected addr=10.0.0.1:49152 \
                 session{protocol=\"mrp\" id=1 addr=10.0.0.1:49152}",
                "INFO  ratv] deep session{protocol=\"mrp\" id=1 addr=10.0.0.1:49152}:inner",
            ],
            rests
        );
    }

    /// ratv `session` spans have level error and target `ratv::log`. Without the debug log, a
    /// ratv warning keeps its span. A filter for only one other ratv module drops the span.
    #[test]
    fn session_span_without_debug_log() {
        let emit = || {
            let span = tracing::error_span!(target: "ratv::log", "session", id = 1_u32);
            let _entered = span.enter();
            tracing::warn!(target: "ratv::companion::io", "skipped");
        };
        let (sub, normal) = subscriber(option_filter(false, false), false);
        tracing::subscriber::with_default(sub, emit);
        let (sub, module) = subscriber(env_filter_of("ratv::companion=debug"), false);
        tracing::subscriber::with_default(sub, emit);
        let (sub, with_ratv) = subscriber(env_filter_of("ratv=info,ratv::companion=debug"), false);
        tracing::subscriber::with_default(sub, emit);
        let rest = |c: &Capture| -> Vec<String> {
            c.lines()
                .iter()
                .map(|l| l.rsplit_once("] ").expect("message").1.to_owned())
                .collect()
        };
        assert_eq!(vec!["skipped session{id=1}"], rest(&normal));
        assert_eq!(vec!["skipped"], rest(&module));
        assert_eq!(vec!["skipped session{id=1}"], rest(&with_ratv));
    }

    #[test]
    fn log_records_keep_their_target() {
        let emit = || {
            let tracer = LogTracer::new();
            for (level, target, text) in [
                (log::Level::Info, "hyper::server", "hyper info"),
                (log::Level::Debug, "hyper::server", "hyper detail"),
                (
                    log::Level::Debug,
                    "uc_intg_appletv::driver",
                    "driver detail",
                ),
                (log::Level::Debug, "ucr_integration::msg", "message"),
            ] {
                tracer.log(
                    &log::Record::builder()
                        .level(level)
                        .target(target)
                        .module_path_static(Some(target))
                        .args(format_args!("{text}"))
                        .build(),
                );
            }
        };
        let (sub, normal) = subscriber(option_filter(false, false), false);
        tracing::subscriber::with_default(sub, emit);
        let (sub, debug) = subscriber(option_filter(true, false), false);
        tracing::subscriber::with_default(sub, emit);
        let (sub, traced) = subscriber(option_filter(false, true), false);
        tracing::subscriber::with_default(sub, emit);
        let rests = |c: &Capture| -> Vec<String> {
            c.lines()
                .iter()
                .map(|l| split_time(l).1.to_owned())
                .collect()
        };
        assert_eq!(vec!["INFO  hyper::server] hyper info"], rests(&normal));
        assert_eq!(
            vec![
                "INFO  hyper::server] hyper info",
                "DEBUG uc_intg_appletv::driver] driver detail",
                "DEBUG ucr_integration::msg] message",
            ],
            rests(&debug)
        );
        assert_eq!(
            vec![
                "INFO  hyper::server] hyper info",
                "DEBUG ucr_integration::msg] message",
            ],
            rests(&traced)
        );
    }

    /// Splits a journal line without its priority prefix into the time of day and the rest.
    fn split_time_of_day(line: &str) -> (&str, &str) {
        let rest = line.strip_prefix('[').expect("starts with [");
        let (time, rest) = rest.split_once(' ').expect("time");
        let full = format!("2026-11-26T{time}");
        assert_eq!(24, full.len(), "{time}");
        assert!(time.ends_with('Z') && time.as_bytes()[8] == b'.', "{time}");
        assert!(full.parse::<Timestamp>().is_ok(), "{time}");
        (time, rest)
    }

    #[test]
    fn time_of_day_has_no_date() {
        for (full, short) in [
            ("2026-11-26T22:04:31.442Z", "22:04:31.442Z"),
            ("2026-11-26T00:00:00Z", "00:00:00.000Z"),
            ("2026-11-26T23:59:59.9999Z", "23:59:59.999Z"),
            ("1969-12-31T23:59:59.999Z", "23:59:59.999Z"),
        ] {
            let time: Timestamp = full.parse().expect("time");
            assert_eq!(short, TimeOfDay(time).to_string(), "{full}");
        }
    }

    #[test]
    fn journal_lines_have_a_prefix_a_short_time_and_no_level_name() {
        let (sub, capture) = subscriber(option_filter(true, false), true);
        tracing::subscriber::with_default(sub, || {
            tracing::warn!(target: "uc_intg_appletv", "careful");
            tracing::debug!(target: "uc_intg_appletv", "detail");
        });
        let lines = capture.lines();
        let line = lines[0].strip_prefix("<4>").expect("prefix");
        assert_eq!("uc_intg_appletv] careful", split_time_of_day(line).1);
        let line = lines[1].strip_prefix("<6>").expect("prefix");
        assert_eq!("uc_intg_appletv] detail", split_time_of_day(line).1);

        // A line that does not go to the journal has no prefix.
        let (sub, plain) = subscriber(option_filter(true, false), false);
        tracing::subscriber::with_default(sub, || {
            tracing::warn!(target: "uc_intg_appletv", "careful");
        });
        assert_eq!(
            "WARN  uc_intg_appletv] careful",
            split_time(&plain.lines()[0]).1
        );

        assert_eq!("<3>", priority_prefix(Level::ERROR));
        assert_eq!("<4>", priority_prefix(Level::WARN));
        assert_eq!("<5>", priority_prefix(Level::INFO));
        assert_eq!("<6>", priority_prefix(Level::DEBUG));
        assert_eq!("<6>", priority_prefix(Level::TRACE));
    }

    #[test]
    fn journal_lines_have_no_line_breaks() {
        let emit = || {
            let span = tracing::info_span!("session", note = %"a\nb");
            let _enter = span.enter();
            tracing::info!(target: "uc_intg_appletv", text = %"c\r\nd", "one\ntwo\x1b");
        };
        let (sub, journal) = subscriber(option_filter(false, false), true);
        tracing::subscriber::with_default(sub, emit);
        let lines = journal.lines();
        assert_eq!(1, lines.len(), "{lines:?}");
        let line = lines[0].strip_prefix("<5>").expect("prefix");
        assert_eq!(
            "uc_intg_appletv] one two\\x1b text=c  d session{note=a b}",
            split_time_of_day(line).1
        );

        let (sub, plain) = subscriber(option_filter(false, false), false);
        tracing::subscriber::with_default(sub, emit);
        assert_eq!(4, plain.lines().len());
    }

    #[test]
    fn join_lines_replaces_each_break() {
        use std::fmt::Write as _;
        let mut out = String::new();
        let mut joined = JoinLines(&mut out);
        for part in ["", "a\n", "\rb", "\n\n", "c", "ä\nö", "\0e"] {
            joined.write_str(part).expect("write");
        }
        assert_eq!("a  b  cä ö e", out);
    }

    #[test]
    fn empty_rust_log_counts_as_not_set() {
        assert!(rust_log_filter(None).is_none());
        assert!(rust_log_filter(Some("")).is_none());
        let filter = rust_log_filter(Some("hyper::server=debug")).expect("a filter");
        assert_eq!("hyper::server=debug", filter.to_string());
    }

    #[test]
    fn journal_stream_must_match_stderr() {
        assert!(same_stream("2049:123456", 2049, 123_456));
        assert!(!same_stream("2049:123456", 2049, 123_457));
        assert!(!same_stream("2049:123456", 2048, 123_456));
        assert!(!same_stream("2049:abc", 2049, 0));
        assert!(!same_stream("", 0, 0));
        assert!(!same_stream("2049", 2049, 0));
        assert!(!same_stream("2049:123456:1", 2049, 123_456));
    }

    #[test]
    fn filters_select_the_lines() {
        let emit = || {
            tracing::debug!(target: "ratv_companion::connection", "ratv detail");
            tracing::debug!(target: "ucr_integration::engine", "library detail");
            tracing::debug!(target: "hyper::server", "hyper detail");
            tracing::info!(target: "hyper::server", "hyper info");
        };
        let (sub, debug) = subscriber(option_filter(true, false), false);
        tracing::subscriber::with_default(sub, emit);
        let (sub, normal) = subscriber(option_filter(false, false), false);
        tracing::subscriber::with_default(sub, emit);
        let (sub, env) = subscriber(env_filter_of("hyper::server=debug,bad=level"), false);
        tracing::subscriber::with_default(sub, emit);
        let (sub, invalid) = subscriber(env_filter_of("bad=level"), false);
        tracing::subscriber::with_default(sub, || {
            emit();
            tracing::error!(target: "x", "failure");
        });
        let texts = |c: &Capture| -> Vec<String> {
            c.lines()
                .iter()
                .map(|l| l.rsplit_once("] ").expect("message").1.to_owned())
                .collect()
        };
        assert_eq!(
            vec!["ratv detail", "library detail", "hyper info"],
            texts(&debug)
        );
        assert_eq!(vec!["hyper info"], texts(&normal));
        assert_eq!(vec!["hyper detail", "hyper info"], texts(&env));
        assert_eq!(vec!["failure"], texts(&invalid));
    }

    /// ratv logs with `tracing`. The driver needs these lines in its log, with the span.
    #[tokio::test]
    async fn ratv_log_lines_reach_the_log() {
        // With only one dispatcher, `tracing` asks the dispatcher of the thread that first logs at
        // a callsite whether the callsite is on. A test thread without a dispatcher then turns the
        // callsite off for all threads. A second dispatcher that stays alive stops this.
        static SECOND: OnceLock<tracing::Dispatch> = OnceLock::new();
        SECOND.get_or_init(|| tracing::Dispatch::new(tracing::subscriber::NoSubscriber::new()));
        let (sub, capture) = subscriber(option_filter(true, false), false);
        let _guard = tracing::subscriber::set_default(sub);
        // Another test thread can register a callsite before this dispatcher exists and store it
        // as off after the rebuild of `set_default`. A second rebuild turns it on again.
        tracing::callsite::rebuild_interest_cache();
        // Nothing listens on this port, so the connect fails fast (on Windows after about 2 s) and
        // ratv logs it. A fixed port can be in use on a test machine.
        let addr = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .expect("free port");
        let endpoints = ratv::Endpoints::new(Some(addr), None);
        let credentials = crate::config_store::tests::device().credentials;
        let result =
            ratv::AppleTv::connect(&endpoints, &credentials, &ratv::ClientOptions::default()).await;
        assert!(result.is_err());
        let lines = capture.lines();
        assert!(
            lines
                .iter()
                .any(|l| l.contains("connection failed") && l.contains(" session{")),
            "{lines:?}"
        );
    }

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
        assert_eq!("no `x`", RemoteError(&"no `x`").to_string());
        assert_eq!(
            "a\\nb\\r\\u{1b}\u{e5}",
            RemoteError(&"a\nb\r\u{1b}\u{e5}").to_string()
        );
        assert_eq!(
            "a\\u{2028}b\\u{2029}",
            RemoteError(&"a\u{2028}b\u{2029}").to_string()
        );
        // The text comes in parts.
        assert_eq!(
            "a\\nb c",
            RemoteError(&format_args!("{}{} {}", "a\n", "b", "c")).to_string()
        );
        let limit = "\u{e5}".repeat(ERROR_TEXT_CHARS);
        assert_eq!(limit, RemoteError(&limit).to_string());
        let long = "\u{e5}".repeat(ERROR_TEXT_CHARS + 1);
        assert_eq!(format!("{limit}..."), RemoteError(&long).to_string());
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
        assert_eq!("a\\nb", error_text("a\nb".into()));
        assert_eq!("a\\u{2028}b", error_text("a\u{2028}b".into()));
        let long = "\u{e5}".repeat(ERROR_TEXT_CHARS + 1);
        assert_eq!(format!("{out}..."), error_text(long));
    }

    // The `#[proptest]` macro writes paths that the lint finds too long.
    #[allow(unused_qualifications)]
    mod props {
        use super::super::{
            ERROR_TEXT_CHARS, REMOTE_TEXT_CHARS, RemoteError, RemoteText, error_text,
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

        /// The text is written in two parts, so the limit can be in each part.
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
