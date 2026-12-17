// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Reading the driver log. Only this module reads the log file. Checks read the lines of the
//! driver itself with [`driver_log`]. [`RawLog`] has the lines of all crates, for the `log` step,
//! the debug lines of ratv and the log lines of `ucr-integration`.

use super::{Driver, LogMark};

/// Target of the driver lines. The modules of the driver add `::<module>`.
const DRIVER_TARGET: &str = "uc_intg_appletv";

/// One log line: `<time> <level> <spans>: <target>: <message>`. Only a line with spans has the
/// `<spans>: ` part.
pub struct LogLine<'a> {
    /// The whole line.
    pub line: &'a str,
    pub level: &'a str,
    pub target: &'a str,
    pub message: &'a str,
}

impl LogLine<'_> {
    /// True for a line of the driver itself, not of ratv or another crate.
    pub fn is_driver(&self) -> bool {
        is_driver_target(self.target)
    }
}

/// The parts of a log line. `None` for a line without the `<time> <level> <target>:` start, for
/// example the second line of a message.
fn parse_line(line: &str) -> Option<LogLine<'_>> {
    let (_time, rest) = line.split_once(' ')?;
    // The level name is padded to 5 characters, so more than one space can come before it.
    let (level, rest) = rest.trim_start_matches(' ').split_once(' ')?;
    if !["ERROR", "WARN", "INFO", "DEBUG", "TRACE"].contains(&level) {
        return None;
    }
    let (target, message) = split_target(after_spans(rest))?;
    Some(LogLine {
        line,
        level,
        target,
        message,
    })
}

/// The target and the message of `<target>: <message>`. `None` if `text` does not start with a
/// target.
fn split_target(text: &str) -> Option<(&str, &str)> {
    let end = text
        .find(|c: char| !(c.is_alphanumeric() || c == '_' || c == ':'))
        .unwrap_or(text.len());
    let target = text[..end].strip_suffix(':')?;
    let message = match &text[end..] {
        "" => "",
        rest => rest.strip_prefix(' ')?,
    };
    (!target.is_empty() && !target.ends_with(':')).then_some((target, message))
}

/// `text` without the spans at its start: `<name>{<fields>}` or `<name>`, joined with `:`, then
/// `: `. Returns `text` if it starts with no spans. Spans without fields look like a target: they
/// count as spans only when a target with `::`, or the driver target, comes after them.
fn after_spans(text: &str) -> &str {
    let mut rest = text;
    let mut fields = false;
    loop {
        let name = rest
            .find(|c: char| !(c.is_alphanumeric() || c == '_'))
            .unwrap_or(rest.len());
        if name == 0 {
            return text;
        }
        rest = &rest[name..];
        if rest.starts_with('{') {
            let Some(end) = fields_end(rest) else {
                return text;
            };
            rest = &rest[end..];
            fields = true;
        }
        let Some(next) = rest.strip_prefix(':') else {
            return text;
        };
        if let Some(after) = next.strip_prefix(' ') {
            let target =
                || split_target(after).is_some_and(|(t, _)| t.contains("::") || t == DRIVER_TARGET);
            return if fields || target() { after } else { text };
        }
        // `::` is part of a target.
        if next.starts_with(':') {
            return text;
        }
        rest = next;
    }
}

/// The length of the `{<fields>}` at the start of `text`. A `}` in a quoted value does not end
/// the fields.
fn fields_end(text: &str) -> Option<usize> {
    let (mut quoted, mut escaped) = (false, false);
    for (at, c) in text.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            '}' if !quoted => return Some(at + 1),
            _ => {}
        }
    }
    None
}

/// True for the target of the driver or of one of its modules.
fn is_driver_target(target: &str) -> bool {
    target == DRIVER_TARGET
        || target
            .strip_prefix(DRIVER_TARGET)
            .is_some_and(|rest| rest.starts_with("::"))
}

/// The parts of a line of the driver itself. `None` for a line of ratv or another crate.
fn driver_line(line: &str) -> Option<LogLine<'_>> {
    parse_line(line).filter(|l| is_driver_target(l.target))
}

/// True if `text` contains one of `patterns`.
pub fn has_any(text: &str, patterns: &[&str]) -> bool {
    patterns.iter().any(|p| text.contains(p))
}

/// The log after `mark` as raw text. Empty if it cannot be read. Bytes that are not UTF-8, for
/// example a character cut at the mark, become U+FFFD.
fn read_since(driver: &Driver, mark: LogMark) -> String {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut file) = std::fs::File::open(&driver.log) else {
        return String::new();
    };
    let mut bytes = Vec::new();
    if file.seek(SeekFrom::Start(mark.0)).is_err() || file.read_to_end(&mut bytes).is_err() {
        return String::new();
    }
    String::from_utf8(bytes).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

/// The lines of the driver itself in a part of the driver log. Lines of ratv and other crates,
/// and lines without the `<time> <level> <target>:` start, are left out. Methods that search
/// match only the message part of a line.
pub struct DriverLog {
    /// The kept lines, each with a new line at the end.
    text: String,
}

impl DriverLog {
    /// The driver lines of `raw`.
    #[cfg(test)]
    pub fn from_raw(raw: &str) -> Self {
        Self::from_lines(raw.lines().filter(|l| driver_line(l).is_some()))
    }

    fn from_lines<'a>(lines: impl Iterator<Item = &'a str>) -> Self {
        let mut text = String::new();
        for line in lines {
            text.push_str(line);
            text.push('\n');
        }
        Self { text }
    }

    /// All lines, in log order.
    pub fn entries(&self) -> impl Iterator<Item = LogLine<'_>> {
        self.text.lines().filter_map(parse_line)
    }

    /// The lines whose message contains one of `patterns`.
    pub fn matches<'a, 'p>(
        &'a self,
        patterns: &'p [&'p str],
    ) -> impl Iterator<Item = LogLine<'a>> + use<'a, 'p> {
        self.entries().filter(move |l| has_any(l.message, patterns))
    }

    /// True if a message contains `pattern`.
    pub fn contains(&self, pattern: &str) -> bool {
        self.has_any(&[pattern])
    }

    /// True if a message contains one of `patterns`.
    pub fn has_any(&self, patterns: &[&str]) -> bool {
        self.matches(patterns).next().is_some()
    }

    /// The number of lines whose message contains one of `patterns`.
    pub fn count(&self, patterns: &[&str]) -> usize {
        self.matches(patterns).count()
    }

    /// The whole lines whose message contains one of `patterns`.
    pub fn lines_with(&self, patterns: &[&str]) -> Vec<&str> {
        self.matches(patterns).map(|l| l.line).collect()
    }

    /// The index of the first line whose message contains one of `patterns`.
    pub fn first_with(&self, patterns: &[&str]) -> Option<usize> {
        self.entries().position(|l| has_any(l.message, patterns))
    }

    /// The index of the last line whose message contains one of `patterns`.
    pub fn last_with(&self, patterns: &[&str]) -> Option<usize> {
        self.entries()
            .enumerate()
            .filter(|(_, l)| has_any(l.message, patterns))
            .last()
            .map(|(i, _)| i)
    }

    /// The lines before the line at `index`.
    pub fn lines_before(&self, index: usize) -> Self {
        Self::from_lines(self.text.lines().take(index))
    }

    /// The lines from the line at `index`.
    pub fn lines_from(&self, index: usize) -> Self {
        Self::from_lines(self.text.lines().skip(index))
    }
}

/// The driver lines of the driver log after `mark`, read one time. A check that reads the log
/// many times uses a [`LogTail`].
pub fn driver_log(driver: &Driver, mark: LogMark) -> DriverLog {
    let mut tail = LogTail::new(mark);
    tail.read(driver);
    tail.into_log()
}

/// Device and inode number of a file. They change when the file is replaced.
#[cfg(unix)]
fn file_id(meta: &std::fs::Metadata) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt;
    (meta.dev(), meta.ino())
}

/// Without file numbers, a replaced file is seen only when it is shorter.
#[cfg(not(unix))]
fn file_id(_meta: &std::fs::Metadata) -> (u64, u64) {
    (0, 0)
}

/// The driver lines of the driver log after a mark, for a check that reads the log many times.
/// Each [`read`](Self::read) reads only the bytes that are new since the last read. A last line
/// without a line end is not in the log until its end is in the file. If the file is replaced or
/// gets shorter, the next read starts at the mark again. If the file cannot be read, the log is
/// empty.
pub struct LogTail {
    mark: LogMark,
    /// Byte position in the file after the last read.
    offset: u64,
    /// [`file_id`] of the file at the last read.
    file: Option<(u64, u64)>,
    /// Bytes of a last line without a line end.
    pending: Vec<u8>,
    log: DriverLog,
}

impl LogTail {
    /// A reader of the driver log after `mark`. It reads nothing before the first
    /// [`read`](Self::read).
    pub const fn new(mark: LogMark) -> Self {
        Self {
            mark,
            offset: mark.0,
            file: None,
            pending: Vec::new(),
            log: DriverLog {
                text: String::new(),
            },
        }
    }

    /// Read the new bytes of the log of `driver`. Returns all driver lines after the mark.
    pub fn read(&mut self, driver: &Driver) -> &DriverLog {
        if self.read_new(driver).is_err() {
            self.reset();
        }
        &self.log
    }

    /// The driver lines that were read. A last line without a line end is added.
    fn into_log(mut self) -> DriverLog {
        let rest = std::mem::take(&mut self.pending);
        self.add_lines(&rest);
        self.log
    }

    /// Forget what was read, so the next read starts at the mark.
    fn reset(&mut self) {
        self.offset = self.mark.0;
        self.file = None;
        self.pending.clear();
        self.log.text.clear();
    }

    fn read_new(&mut self, driver: &Driver) -> std::io::Result<()> {
        use std::io::{Read, Seek, SeekFrom};
        let mut file = std::fs::File::open(&driver.log)?;
        let meta = file.metadata()?;
        let id = file_id(&meta);
        if meta.len() < self.offset || self.file.is_some_and(|old| old != id) {
            self.reset();
        }
        self.file = Some(id);
        // Also true for a file that ends before the mark.
        if meta.len() <= self.offset {
            return Ok(());
        }
        file.seek(SeekFrom::Start(self.offset))?;
        let read = file.read_to_end(&mut self.pending)?;
        self.offset += read as u64;
        if let Some(end) = self.pending.iter().rposition(|&b| b == b'\n') {
            let mut pending = std::mem::take(&mut self.pending);
            self.add_lines(&pending[..end]);
            pending.drain(..=end);
            self.pending = pending;
        }
        Ok(())
    }

    /// Add the driver lines of `bytes` to the log. Bytes that are not UTF-8 become U+FFFD.
    fn add_lines(&mut self, bytes: &[u8]) {
        for line in bytes.split(|&b| b == b'\n') {
            let line = String::from_utf8_lossy(line);
            let line = line.strip_suffix('\r').unwrap_or(&line);
            if driver_line(line).is_some() {
                self.log.text.push_str(line);
                self.log.text.push('\n');
            }
        }
    }
}

/// A part of the driver log with the lines of all crates. For the `log` step, the debug lines of
/// ratv and the log lines of `ucr-integration`. Other checks use [`DriverLog`].
pub struct RawLog(String);

impl RawLog {
    /// The whole log.
    pub fn whole(driver: &Driver) -> Self {
        Self::since(driver, LogMark::START)
    }

    /// The log after `mark`.
    pub fn since(driver: &Driver, mark: LogMark) -> Self {
        Self(read_since(driver, mark))
    }

    /// True if `text` is anywhere in the log, also in a line of another crate or in a line
    /// without a start. For secrets and for lines of other crates.
    pub fn contains_anywhere(&self, text: &str) -> bool {
        self.0.contains(text)
    }

    /// The panic line and the line after it, which holds the panic message. A panic line has no
    /// `<time> <level> <target>:` start, so the raw text is read. Panic text in the message of a
    /// log line does not count.
    pub fn panic_line(&self) -> Option<String> {
        let mut lines = self.0.lines();
        let line = lines.find(|l| l.starts_with("thread '") && l.contains(" panicked at "))?;
        Some(match lines.next() {
            Some(message) => format!("{line} {message}"),
            None => line.to_owned(),
        })
    }

    /// The lines with the log level `level`, from all crates.
    pub fn level_lines<'a>(&'a self, level: &'a str) -> impl Iterator<Item = LogLine<'a>> {
        self.0
            .lines()
            .filter_map(parse_line)
            .filter(move |l| l.level == level)
    }

    /// Numbers of debug lines of the driver and of ratv. A line starts with
    /// `<time> <level> <target>:`, so a text in a message does not count.
    pub fn debug_lines(&self) -> (usize, usize) {
        let (mut driver, mut ratv) = (0, 0);
        for line in self.0.lines().filter_map(parse_line) {
            if line.level != "DEBUG" {
                continue;
            }
            match line.target {
                target if is_driver_target(target) => driver += 1,
                // The prefix also covers the other ratv crates, such as ratv_mrp, as in the log
                // filter of the driver.
                target if target.starts_with("ratv") => ratv += 1,
                _ => {}
            }
        }
        (driver, ratv)
    }
}

/// A driver log line with `message` and the driver target, with a new line at the end.
#[cfg(test)]
pub fn test_line(message: &str) -> String {
    format!("2026-11-28T10:00:00.000000Z  INFO uc_intg_appletv::device::actor: {message}\n")
}

/// The part of `src` before the first inline test module: a `#[cfg(test)]` line with a
/// `mod <name> {` line right after it, see [`is_inline_mod`]. The `#[cfg(test)]` line starts at
/// column 0 and the `mod` line has no comment after `{`. A `mod name;` file module does not
/// count. Source checks use it, so text that is only in test modules does not count.
#[cfg(test)]
pub fn code_part(src: &str) -> &str {
    const CFG_TEST: &str = "\n#[cfg(test)]\n";
    src.match_indices(CFG_TEST)
        .find(|&(at, _)| {
            src[at + CFG_TEST.len()..]
                .lines()
                .next()
                .is_some_and(is_inline_mod)
        })
        .map_or(src, |(at, _)| &src[..at])
}

/// Whether `line` starts an inline module: `mod name {` after optional spaces and an optional
/// `pub` or `pub(...)`.
#[cfg(test)]
fn is_inline_mod(line: &str) -> bool {
    let line = line.trim_start();
    let item = match line.strip_prefix("pub") {
        Some(rest) => match rest.strip_prefix('(') {
            Some(scope) => scope.split_once(')').map_or("", |(_, item)| item),
            None => rest,
        },
        None => line,
    };
    item.trim_start()
        .strip_prefix("mod ")
        .and_then(|rest| rest.strip_suffix('{'))
        .map(str::trim)
        .is_some_and(|name| {
            !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_')
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use test_line as line;

    fn log_of(raw: &str) -> DriverLog {
        DriverLog::from_raw(raw)
    }

    /// A driver with a new empty folder in the temp folder for one test.
    fn test_driver(name: &str) -> Driver {
        let dir =
            std::env::temp_dir().join(format!("remote-sim-log-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("test folder");
        Driver::new(std::path::Path::new("none"), &dir, 0)
    }

    #[test]
    fn only_driver_lines_count() {
        let parsed = parse_line("2026-11-28T10:00:00.000Z  WARN uc_intg_appletv: [A] x y")
            .expect("a log line");
        assert_eq!(
            ("WARN", "uc_intg_appletv", "[A] x y"),
            (parsed.level, parsed.target, parsed.message)
        );
        assert!(
            parse_line("[A] connection closed").is_none(),
            "no level and target"
        );
        assert!(
            parse_line("t  NOTE uc_intg_appletv: x").is_none(),
            "unknown level"
        );
        assert!(parse_line("t  INFO a b: x").is_none(), "no target");
        // A message that holds text like a driver line start.
        let ratv = "t DEBUG ratv::mrp: got t  INFO uc_intg_appletv: [A] connection closed\n\
                    t DEBUG ratv::apple_tv: connection failed protocol=mrp\n\
                    trace t  INFO uc_intg_appletv: [A] connection closed\n";
        let closed = ["connection closed"];
        assert_eq!(0, log_of(ratv).count(&closed), "ratv lines");
        assert_eq!(0, log_of(ratv).count(&["connection failed"]), "ratv lines");
        assert!(log_of(ratv).lines_with(&closed).is_empty());
        let log = format!("{ratv}{}", line("[A] connection closed"));
        assert_eq!(
            vec![line("[A] connection closed").trim_end()],
            log_of(&log).lines_with(&closed)
        );
        assert_eq!(1, log_of(&log).count(&closed));
    }

    #[test]
    fn real_lines_are_parsed() {
        let real = "2026-11-26T22:04:31.442817Z DEBUG device{name=\"A: \\\"b}\"}:\
                    session{protocol=\"mrp\" id=3 addr=192.168.1.20:49152}: ratv::mrp: connected \
                    addr=192.168.1.20:49152";
        let parsed = parse_line(real).expect("a log line");
        assert_eq!(real, parsed.line);
        assert_eq!(
            ("DEBUG", "ratv::mrp", "connected addr=192.168.1.20:49152"),
            (parsed.level, parsed.target, parsed.message)
        );
        // A span without fields comes before a target, not before a message.
        for (line, target, message) in [
            (
                "t DEBUG setup: uc_intg_appletv::setup: scan",
                "uc_intg_appletv::setup",
                "scan",
            ),
            ("t DEBUG a:b: uc_intg_appletv: x", "uc_intg_appletv", "x"),
            ("t  INFO conn{id=1}:setup: ratv: x", "ratv", "x"),
            (
                "t  INFO uc_intg_appletv: Listening on: 127.0.0.1:9090",
                "uc_intg_appletv",
                "Listening on: 127.0.0.1:9090",
            ),
            ("t  INFO ratv: note: x", "ratv", "note: x"),
        ] {
            let parsed = parse_line(line).expect(line);
            assert_eq!((target, message), (parsed.target, parsed.message), "{line}");
        }
        assert!(
            parse_line("t  INFO conn{id=1: ratv: x").is_none(),
            "open fields"
        );
        let error = parse_line("2026-11-26T22:04:31.442Z ERROR uc_intg_appletv: broken")
            .expect("ERROR line");
        assert_eq!(("ERROR", "broken"), (error.level, error.message));
        let trace = parse_line("t TRACE uc_intg_appletv::device: x").expect("TRACE line");
        assert_eq!("TRACE", trace.level);
        let empty = parse_line("t  INFO uc_intg_appletv:").expect("empty message");
        assert_eq!("", empty.message);
        assert!(driver_line("t  INFO uc_intg_appletv: x").is_some());
        assert!(driver_line("t  INFO uc_intg_appletv::device::actor: x").is_some());
        assert!(
            driver_line("t  INFO uc_intg_appletv_x: x").is_none(),
            "another crate"
        );
        assert!(driver_line("t  INFO uc_intg_appletvx::a: x").is_none());
    }

    #[test]
    fn driver_log_keeps_only_driver_lines() {
        let raw = format!(
            "{}t DEBUG ratv::mrp: [A] b\n  continuation of a message\n{}{}",
            line("[A] a"),
            line("[A] c"),
            line("[A] a")
        );
        let log = log_of(&raw);
        assert_eq!(
            format!("{}{}{}", line("[A] a"), line("[A] c"), line("[A] a")),
            log.text
        );
        assert!(!log.contains("continuation"));
        assert!(!log.contains("] b"));
        assert!(log.contains("[A] c"));
        assert!(!log.contains("INFO"), "the header is not matched");
        assert_eq!(2, log.count(&["[A] a"]));
        assert_eq!(Some(1), log.first_with(&["[A] c"]));
        assert_eq!(Some(2), log.last_with(&["[A] a"]));
        assert_eq!(None, log.last_with(&["[A] d"]));
        assert_eq!(line("[A] a"), log.lines_before(1).text);
        assert_eq!(
            format!("{}{}", line("[A] c"), line("[A] a")),
            log.lines_from(1).text
        );
    }

    #[test]
    fn bytes_that_are_not_utf8_do_not_stop_the_next_lines() {
        let driver = test_driver("utf8");
        let first = line("[A] \u{e4}");
        let mut bytes = first.clone().into_bytes();
        bytes.extend_from_slice(b"\xff\xfe broken\n");
        bytes.extend_from_slice(line("[A] next").as_bytes());
        std::fs::write(&driver.log, &bytes).expect("write");
        // The mark is inside the two bytes of `ä` in the first line.
        let mark = LogMark::at(first.len() as u64 - 2);
        let raw = read_since(&driver, mark);
        assert_eq!(
            format!("\u{fffd}\n\u{fffd}\u{fffd} broken\n{}", line("[A] next")),
            raw
        );
        let parsed = raw.lines().filter_map(parse_line).collect::<Vec<_>>();
        assert_eq!(1, parsed.len());
        assert_eq!("[A] next", parsed[0].message);
        assert!(driver_log(&driver, LogMark::START).contains("[A] next"));
        assert_eq!("", read_since(&driver, LogMark::at(1000)), "after the end");
        let _ = std::fs::remove_dir_all(&driver.dir);
        assert_eq!("", read_since(&driver, LogMark::START), "no file");
    }

    #[test]
    fn log_tail_reads_only_new_bytes() {
        let driver = test_driver("tail-new");
        driver.append_test_log(&line("[A] before the mark"));
        let mut tail = LogTail::new(driver.log_len());
        assert_eq!("", tail.read(&driver).text, "nothing after the mark");
        let a = line("[A] a");
        driver.append_test_log(&format!("{a}t DEBUG ratv::mrp: x\n"));
        assert_eq!(a, tail.read(&driver).text);
        assert_eq!(driver.log_len().0, tail.offset);
        // A read without new bytes keeps the lines.
        assert_eq!(a, tail.read(&driver).text);
        // Bytes before the offset are not read again: a change there is not seen.
        let len = std::fs::metadata(&driver.log).expect("metadata").len();
        let changed = line("[A] b");
        assert_eq!(a.len(), changed.len());
        let mut bytes = std::fs::read(&driver.log).expect("read");
        let at = bytes.len() - "t DEBUG ratv::mrp: x\n".len() - a.len();
        bytes[at..at + a.len()].copy_from_slice(changed.as_bytes());
        // Written in place, so the file is the same file with the same length.
        {
            use std::io::Write;
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .open(&driver.log)
                .expect("open");
            file.write_all(&bytes).expect("write");
        }
        assert_eq!(len, std::fs::metadata(&driver.log).expect("metadata").len());
        let c = line("[A] c");
        driver.append_test_log(&c);
        assert_eq!(format!("{a}{c}"), tail.read(&driver).text);
        assert_eq!(
            format!("{changed}{c}"),
            driver_log(&driver, tail.mark).text,
            "a read from the mark"
        );
        let _ = std::fs::remove_dir_all(&driver.dir);
    }

    #[test]
    fn log_tail_waits_for_the_end_of_the_last_line() {
        let driver = test_driver("tail-partial");
        let a = line("[A] a");
        let b = line("[A] b");
        let (start, end) = b.split_at(b.len() - 4);
        driver.append_test_log(&format!("{a}{start}"));
        let mut tail = LogTail::new(LogMark::START);
        assert_eq!(a, tail.read(&driver).text, "no line end yet");
        assert_eq!(a, tail.read(&driver).text, "no new bytes");
        assert_eq!(
            format!("{a}{start}\n"),
            driver_log(&driver, LogMark::START).text,
            "one read takes the cut line"
        );
        driver.append_test_log(end);
        assert_eq!(format!("{a}{b}"), tail.read(&driver).text);
        // A line end that is cut from its `\r`.
        driver.append_test_log("t  INFO uc_intg_appletv: c\r");
        assert_eq!(format!("{a}{b}"), tail.read(&driver).text);
        driver.append_test_log("\n");
        assert_eq!(
            format!("{a}{b}t  INFO uc_intg_appletv: c\n"),
            tail.read(&driver).text
        );
        let _ = std::fs::remove_dir_all(&driver.dir);
    }

    #[test]
    fn log_tail_starts_again_after_a_shorter_or_new_file() {
        let driver = test_driver("tail-short");
        let before = line("[A] before the mark");
        let a = line("[A] a");
        let b = line("[A] b");
        driver.append_test_log(&before);
        let mark = driver.log_len();
        let mut tail = LogTail::new(mark);
        driver.append_test_log(&format!("{a}{b}[A] cut"));
        assert_eq!(format!("{a}{b}"), tail.read(&driver).text);
        // Shorter, but longer than the mark: read from the mark, as one read does.
        let c = line("[A] c");
        std::fs::write(&driver.log, format!("{before}{c}")).expect("write");
        assert_eq!(c, tail.read(&driver).text);
        assert_eq!(c, driver_log(&driver, mark).text);
        // Shorter than the mark.
        std::fs::write(&driver.log, "x\n").expect("write");
        assert_eq!("", tail.read(&driver).text);
        assert_eq!("", driver_log(&driver, mark).text);
        // Longer again.
        std::fs::write(&driver.log, format!("{before}{a}{c}")).expect("write");
        assert_eq!(format!("{a}{c}"), tail.read(&driver).text);
        // A new file that is longer than the old one.
        #[cfg(unix)]
        {
            let new = driver.dir.join("new.log");
            std::fs::write(&new, format!("{before}{b}{b}{b}")).expect("write");
            std::fs::rename(&new, &driver.log).expect("rename");
            assert_eq!(format!("{b}{b}{b}"), tail.read(&driver).text);
        }
        std::fs::remove_file(&driver.log).expect("remove");
        assert_eq!("", tail.read(&driver).text, "no file");
        driver.append_test_log(&format!("{before}{a}"));
        assert_eq!(a, tail.read(&driver).text, "a file again");
        let _ = std::fs::remove_dir_all(&driver.dir);
    }

    #[test]
    fn log_levels_come_from_the_line_start() {
        let log = RawLog(
            "t ERROR uc_intg_appletv: a\n\
             t  INFO uc_intg_appletv: text with ERROR and WARN in it\n\
             t  WARN ratv::mrp: b\n\
             ERROR at the start\n"
                .to_owned(),
        );
        let lines = |level| log.level_lines(level).map(|l| l.line).collect::<Vec<_>>();
        assert_eq!(vec!["t ERROR uc_intg_appletv: a"], lines("ERROR"));
        assert_eq!(vec!["t  WARN ratv::mrp: b"], lines("WARN"));
        assert!(log.contains_anywhere("ERROR at the start"));
        let driver = |level| {
            log.level_lines(level)
                .map(|l| l.is_driver())
                .collect::<Vec<_>>()
        };
        assert_eq!(vec![true], driver("ERROR"));
        assert_eq!(vec![false], driver("WARN"));
    }

    #[test]
    fn panic_line_finds_the_panic() {
        let panic_line = |text: &str| RawLog(text.to_owned()).panic_line();
        assert_eq!(None, panic_line(""));
        assert_eq!(None, panic_line(&line("[A] connected")));
        assert_eq!(
            None,
            panic_line(&line("[A] title: Everybody panicked at once")),
            "Apple TV text"
        );
        assert_eq!(
            None,
            panic_line(&line("[A] title: thread 'a' panicked at b")),
            "Apple TV text with the whole panic text"
        );
        assert_eq!(
            Some("thread '<unnamed>' (7) panicked at src/x.rs:1:2: boom".to_owned()),
            panic_line("thread '<unnamed>' (7) panicked at src/x.rs:1:2:\nboom\n"),
        );
        assert_eq!(
            Some("thread 'main' panicked at src/x.rs:1:2:".to_owned()),
            panic_line(&format!(
                "{}thread 'main' panicked at src/x.rs:1:2:",
                line("[A] a")
            )),
            "no message line"
        );
    }

    #[test]
    fn code_part_ends_at_the_first_inline_test_module() {
        let code = "fn a() {}";
        for module in [
            "mod tests {",
            "mod page_tests {",
            "pub mod tests {",
            "pub(crate) mod foo_tests {",
            "pub(in crate::device) mod tests {",
            "    mod tests {",
            "    pub mod tests {",
        ] {
            let src = format!("{code}\n#[cfg(test)]\n{module}\n    fn t() {{}}\n}}\n");
            assert_eq!(code, code_part(&src), "{module}");
        }
        for before in [
            "fn a() {}\n#[cfg(test)]\nfn helper() {}",
            "fn a() {}\n#[cfg(test)]\nmod test_util;\nfn b() {}",
        ] {
            let src = format!("{before}\n#[cfg(test)]\nmod tests {{\n}}\n");
            assert_eq!(before, code_part(&src), "{before:?}");
        }
        for src in [
            "fn a() {}\n#[cfg(test)]\nmod tests;\n",
            "fn a() {}\n#[cfg(test)]\npub(crate) mod tests;\n",
            "fn a() {}\n#[cfg(test)]\nmodule_tests {\n",
            "fn a() {}\n#[cfg(test)]\n",
            "fn a() {}",
            "",
        ] {
            assert_eq!(src, code_part(src), "{src:?}");
        }
    }

    #[test]
    fn test_line_matches_the_driver_layout() {
        let line = line("x");
        let parsed = parse_line(line.trim_end()).expect("a log line");
        assert_eq!(
            ("INFO", "uc_intg_appletv::device::actor", "x"),
            (parsed.level, parsed.target, parsed.message)
        );
        // The layout of the log output of `ucr-integration` for a file.
        assert!(line.starts_with("2026-11-28T10:00:00.000000Z  INFO "));
        let cargo = include_str!("../../../../Cargo.toml");
        let package = DRIVER_TARGET.replace('_', "-");
        assert!(
            cargo.contains(&format!("\nname = \"{package}\"\n")),
            "the target is the crate name"
        );
        assert!(
            cargo.contains("\nratv = {"),
            "the ratv target prefix is a driver dependency"
        );
    }

    #[test]
    fn debug_lines_count_only_the_level_and_target() {
        let log = RawLog(
            "2026-11-28T10:00:00.123Z DEBUG uc_intg_appletv::device::actor: [A] x\n\
             2026-11-28T10:00:00.124Z  INFO uc_intg_appletv: title: A DEBUG song\n\
             DEBUG at the start\n\
             2026-11-28T10:00:00.125Z DEBUG ratv::apple_tv: connected\n\
             2026-11-28T10:00:00.126Z DEBUG ratv: other\n\
             2026-11-28T10:00:00.127Z DEBUG ucr_integration::transport: other crate\n\
             2026-11-28T10:00:00.128Z TRACE uc_intg_appletv: trace\n\
             2026-11-28T10:00:00.129Z TRACE ratv::mrp: trace\n"
                .to_owned(),
        );
        assert_eq!((1, 2), log.debug_lines());
        assert_eq!((0, 0), RawLog(String::new()).debug_lines());
    }
}
