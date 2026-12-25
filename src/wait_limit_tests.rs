// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Checks that the waits of the tests use [`WAIT_LIMIT`] through the shared helpers, that each
//! fixed sleep in the tests has a label, and that only `test_support.rs` builds a test Remote.
//!
//! The check finds a limit only in a `timeout`, a `timeout_at`, a deadline from
//! `Instant::now() +`, a read timeout or an `elapsed() >` check. A wait-until loop uses
//! [`until`], [`until_with`], [`until_async`] or [`until_async_within`]: only `test_support.rs`
//! may build a deadline from `WAIT_LIMIT`. Other files use `WAIT_LIMIT` only in
//! `timeout(WAIT_LIMIT, ..)` and `set_read_timeout(Some(WAIT_LIMIT))`, for a wait that needs no
//! loop, and as a limit given to the code under test that the test does not expect it to reach
//! (not checked).
//!
//! Each `sleep(` call has one of the [`SLEEP_LABELS`] as the first words of a comment on its
//! line or on the 3 lines above it. The check finds only the label: it does not know whether the
//! sleep is of the class that the label names. An `expect_silence(` call of the test Remote
//! waits a fixed time too, and needs the [`TIME_FOR`] label.
//!
//! Only `test_support.rs` builds a test Remote (see [`TEST_REMOTE_STARTS`]): its helper gives
//! the test Remote `WAIT_LIMIT` for each wait. The default of the test Remote is shorter.
//!
//! The check reads only `src/`. `tests/process.rs` runs the built binary and cannot use
//! `test_support.rs`: it builds its own test Remote and follows the rules of `test_support.rs` by
//! hand.
//!
//! It reads the code as text, so it has limits. Not known: a limit in a variable or given to a
//! helper, a deadline from a saved `Instant` or from an alias of `Instant` or of `TestRemote`
//! (`use .. as`), a loop in a `timeout`, strings over lines, raw strings, block comments, a `'"'`
//! char, attributes over lines between `#[cfg(test)]` and `mod`, a loop on `elapsed() <`, a limit
//! before `elapsed()` (`x <= t.elapsed()`), `sleep_until(`, a helper that sleeps, other calls with
//! a limit (`recv_timeout(`, `set_write_timeout(`), `#[cfg(test)]` items outside a test `mod`, and
//! a long time in `expect_silence(`. The kind of a file comes from its name only, and one label
//! can cover two sleeps.
//! Some of these give a wrong hit (the test fails), others a miss.
//!
//! [`WAIT_LIMIT`]: crate::test_support::WAIT_LIMIT
//! [`until`]: crate::test_support::until
//! [`until_with`]: crate::test_support::until_with
//! [`until_async`]: crate::test_support::until_async
//! [`until_async_within`]: crate::test_support::until_async_within

/// Marks a time in test code that is not `WAIT_LIMIT`: a limit that the test checks, a time given
/// to the code under test, or a limit of a fake. A reason must follow it.
const OWN_LIMIT: &str = "// Own limit:";

/// Code that takes a time limit, without spaces. It must start a name: the char before it is
/// not part of a name, or white space comes between them. `elapsed()>` in an `assert` is a check
/// of a time, not a limit. This file is not checked, as it has these texts.
const LIMIT_TAKERS: [&str; 5] = [
    "timeout(",
    "timeout_at(",
    "Instant::now()+",
    "set_read_timeout(Some(",
    "elapsed()>",
];

/// The limits that are allowed without an [`OWN_LIMIT`] comment, without spaces.
const SHARED_LIMITS: [&str; 2] = ["WAIT_LIMIT", "crate::test_support::WAIT_LIMIT"];

/// The [`LIMIT_TAKERS`] that may take a [`SHARED_LIMITS`] limit outside [`Kind::Helpers`]: a
/// wait without a loop.
const SHARED_TAKERS: [&str; 2] = ["timeout(", "set_read_timeout(Some("];

/// Calls that sleep a fixed time. They must start a name, as the [`LIMIT_TAKERS`]. A definition
/// (`fn sleep(`) is no call.
const SLEEPERS: [&str; 2] = ["sleep(", SILENCE];

/// The call of the test Remote that waits a fixed time for no message. It needs the
/// [`TIME_FOR`] label, not any of the [`SLEEP_LABELS`].
const SILENCE: &str = "expect_silence(";

/// The calls that build a test Remote. Outside [`Kind::Helpers`] they are not allowed.
const TEST_REMOTE_STARTS: [&str; 2] = ["TestRemote::connect(", "TestRemote::builder("];

/// The label of a sleep that gives time for a check that nothing more comes. Its reason on the
/// same line must contain [`MUST_NOT_COME`].
const TIME_FOR: &str = "// Time for ";

/// The words that the reason of a [`TIME_FOR`] label must contain.
const MUST_NOT_COME: &str = "that must not come";

/// The labels of a fixed sleep, one for each class. A reason must follow each one.
const SLEEP_LABELS: [&str; 7] = [
    // Orders steps where nothing depends on an async result, or, with paused time, lets all
    // ready tasks run first.
    "// Only orders the steps:",
    // Time for a check that nothing more comes, after the wait for the positive part.
    TIME_FOR,
    // A time that the test checks or gives to the code.
    "// Part of the time check:",
    // No state shows the end of a step. The comment says that the test checks less when that
    // end comes late.
    "// No state shows this end:",
    // A delay of a fake or of the code under test, not a step of the test.
    "// Fake delay:",
    // The poll step of a wait-until loop.
    "// Poll step:",
    // A sleep in a loop with its own limit.
    OWN_LIMIT,
];

/// What a file is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Product code: only its test `mod` is checked, see [`test_start`].
    Code,
    /// A test file: the whole file is checked.
    Test,
    /// `test_support.rs`: a test file that may build a deadline from `WAIT_LIMIT`.
    Helpers,
}

/// The index of the first line of test code: the first `#[cfg(test)]` before a `mod` with a
/// body. Attributes, comments and blank lines between them are skipped. `None` without one: a
/// `#[cfg(test)]` item outside such a `mod` is not checked.
fn test_start(lines: &[&str]) -> Option<usize> {
    const CFG: &str = "#[cfg(test)]";
    let is_cfg = |line: &str| line.trim_start().starts_with(CFG);
    (0..lines.len()).filter(|&i| is_cfg(lines[i])).find(|&i| {
        let after = lines[i].trim_start()[CFG.len()..].trim_start();
        let next = if after.is_empty() {
            lines[i + 1..]
                .iter()
                .map(|l| code(l).trim())
                .find(|l| !l.is_empty() && !l.starts_with("#["))
                .unwrap_or("")
        } else {
            code(after).trim()
        };
        // Leave out `pub` or `pub(...)`.
        let next = next.strip_prefix("pub").map_or(next, |rest| {
            let rest = rest.trim_start();
            rest.strip_prefix('(')
                .and_then(|r| r.split_once(')'))
                .map_or(rest, |(_, r)| r)
                .trim_start()
        });
        next.starts_with("mod ") && next.ends_with('{')
    })
}

/// The part of `line` before a `//` comment. A `//` in a string, as in a URL, is code. Works per
/// line: a string over lines, a `'"'` char and block comments are not known.
fn code(line: &str) -> &str {
    let (mut in_string, mut escaped, mut slash) = (false, false, false);
    for (i, c) in line.char_indices() {
        if in_string {
            match c {
                _ if escaped => escaped = false,
                '\\' => escaped = true,
                '"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match c {
            '"' => in_string = true,
            '/' if slash => return &line[..i - 1],
            _ => {}
        }
        slash = c == '/';
    }
    line
}

/// Whether `c` can be part of a name.
fn is_name(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The test code of a file: the whole file for a test file, else the part from [`test_start`].
struct TestCode<'a> {
    lines: Vec<&'a str>,
    /// The code without comments and white space, so that code split over lines is found too.
    squeezed: String,
    /// For each byte of `squeezed`: the line of its char, and whether white space comes before
    /// the char.
    bytes: Vec<(u32, bool)>,
}

impl<'a> TestCode<'a> {
    /// `None` for product code without a test `mod`.
    fn new(text: &'a str, kind: Kind) -> Option<Self> {
        let lines: Vec<&str> = text.lines().collect();
        let start = if kind == Kind::Code {
            test_start(&lines)?
        } else {
            0
        };
        let mut squeezed = String::with_capacity(text.len());
        let mut bytes = Vec::with_capacity(text.len());
        for (i, line) in lines.iter().enumerate().skip(start) {
            let i = u32::try_from(i).expect("fewer than 2^32 lines");
            let mut gap = true;
            for c in code(line).chars() {
                if c.is_whitespace() {
                    gap = true;
                } else {
                    squeezed.push(c);
                    bytes.extend(std::iter::repeat_n((i, gap), c.len_utf8()));
                    gap = false;
                }
            }
        }
        Some(Self {
            lines,
            squeezed,
            bytes,
        })
    }

    /// The places of `name` in the code where it starts a name. For example
    /// `quick_http_with_timeout(` is a setting, not `timeout(`.
    fn calls(&self, name: &'static str) -> impl Iterator<Item = usize> + '_ {
        self.squeezed.match_indices(name).filter_map(|(pos, _)| {
            let gap = self.bytes[pos].1;
            let after_name = self.squeezed[..pos]
                .chars()
                .next_back()
                .is_some_and(is_name);
            (gap || !after_name).then_some(pos)
        })
    }

    /// Whether one of `labels`, with a reason after it, starts a comment on `line` or on the 3
    /// lines above it. The reason of [`TIME_FOR`] must contain [`MUST_NOT_COME`] on that line.
    fn labeled(&self, line: usize, labels: &[&str]) -> bool {
        self.lines[line.saturating_sub(3)..=line].iter().any(|l| {
            let comment = &l[code(l).len()..];
            labels.iter().any(|&label| {
                comment.strip_prefix(label).is_some_and(|reason| {
                    !reason.trim().is_empty()
                        && (label != TIME_FOR || reason.contains(MUST_NOT_COME))
                })
            })
        })
    }

    /// Whether the `taker` call at `pos` is checked in another way or needs no check.
    fn skips_limit(&self, taker: &str, pos: usize) -> bool {
        let before = &self.squeezed[..pos];
        match taker {
            // The deadline of `timeout_at(Instant::now() + ..)` is checked with `timeout_at(`.
            "Instant::now()+" => before.ends_with("timeout_at("),
            "elapsed()>" => {
                let statement = before.rfind([';', '{', '}']).map_or(0, |i| i + 1);
                let before = &before[statement..];
                ["assert!(", "assert_eq!(", "assert_ne!("]
                    .iter()
                    .any(|m| before.contains(m))
            }
            _ => false,
        }
    }

    /// The code that starts at the limit of the `taker` call at `pos`.
    fn limit_text(&self, taker: &str, pos: usize) -> &str {
        let limit = &self.squeezed[pos + taker.len()..];
        match taker {
            "elapsed()>" => limit.strip_prefix('=').unwrap_or(limit),
            // `timeout_at(Instant::now() + WAIT_LIMIT, ..)`.
            "timeout_at(" => limit
                .split_once("Instant::now()+")
                .filter(|(head, _)| !head.contains(','))
                .map_or(limit, |(_, rest)| rest),
            _ => limit,
        }
    }

    /// The wrong time limits, as `line: text`:
    /// - a limit that is not one of [`SHARED_LIMITS`] and has no [`OWN_LIMIT`] comment on the line
    ///   or on the 3 lines above it;
    /// - outside [`Kind::Helpers`], a shared limit after a taker that is not in [`SHARED_TAKERS`],
    ///   with a hint at the end.
    fn limit_hits(&self, kind: Kind) -> Vec<String> {
        // The limit is the whole argument or operand: `WAIT_LIMIT / 2` is not the shared limit.
        let ends_limit = |rest: &str| {
            rest.is_empty()
                || rest.starts_with([',', ')', ';', '{'])
                || rest.starts_with("&&")
                || rest.starts_with("||")
        };
        let mut found = Vec::new();
        for taker in LIMIT_TAKERS {
            for pos in self.calls(taker) {
                if self.skips_limit(taker, pos) {
                    continue;
                }
                let limit = self.limit_text(taker, pos);
                let line = self.bytes[pos].0 as usize;
                let shared = SHARED_LIMITS
                    .iter()
                    .any(|shared| limit.strip_prefix(shared).is_some_and(ends_limit));
                let shown = self.lines[line].trim();
                if shared {
                    if kind != Kind::Helpers && !SHARED_TAKERS.contains(&taker) {
                        let hint = if taker == "timeout_at(" {
                            "use timeout(WAIT_LIMIT, ..)"
                        } else {
                            "use test_support::until"
                        };
                        found.push(format!("{}: {shown} ({hint})", line + 1));
                    }
                } else if !self.labeled(line, &[OWN_LIMIT]) {
                    found.push(format!("{}: {shown}", line + 1));
                }
            }
        }
        found
    }

    /// The [`SLEEPERS`] calls without one of the [`SLEEP_LABELS`] ([`TIME_FOR`] for
    /// [`SILENCE`]) on the line or on the 3 lines above it, as `line: text`.
    fn sleep_hits(&self) -> Vec<String> {
        let mut found = Vec::new();
        for sleeper in SLEEPERS {
            let labels: &[&str] = if sleeper == SILENCE {
                &[TIME_FOR]
            } else {
                &SLEEP_LABELS
            };
            for pos in self.calls(sleeper) {
                let (line, gap) = self.bytes[pos];
                let line = line as usize;
                let is_fn = gap && self.squeezed[..pos].ends_with("fn") && self.bytes[pos - 2].1;
                if !is_fn && !self.labeled(line, labels) {
                    found.push(format!("{}: {}", line + 1, self.lines[line].trim()));
                }
            }
        }
        found
    }

    /// Outside [`Kind::Helpers`], the [`TEST_REMOTE_STARTS`] calls, as `line: text`.
    fn test_remote_hits(&self, kind: Kind) -> Vec<String> {
        if kind == Kind::Helpers {
            return Vec::new();
        }
        TEST_REMOTE_STARTS
            .iter()
            .flat_map(|start| self.calls(start))
            .map(|pos| {
                let line = self.bytes[pos].0 as usize;
                format!("{}: {}", line + 1, self.lines[line].trim())
            })
            .collect()
    }
}

/// [`TestCode::limit_hits`] of `text`.
fn limit_hits(text: &str, kind: Kind) -> Vec<String> {
    TestCode::new(text, kind).map_or_else(Vec::new, |test_code| test_code.limit_hits(kind))
}

/// [`TestCode::sleep_hits`] of `text`.
fn sleep_hits(text: &str, kind: Kind) -> Vec<String> {
    TestCode::new(text, kind).map_or_else(Vec::new, |test_code| test_code.sleep_hits())
}

/// [`TestCode::test_remote_hits`] of `text`.
fn test_remote_hits(text: &str, kind: Kind) -> Vec<String> {
    TestCode::new(text, kind).map_or_else(Vec::new, |test_code| test_code.test_remote_hits(kind))
}

/// A wait-until in the tests uses the helpers of `test_support.rs`, which use `WAIT_LIMIT`. Other
/// files use `WAIT_LIMIT` only in the [`SHARED_TAKERS`]. Any other limit of the forms in
/// [`LIMIT_TAKERS`] has an [`OWN_LIMIT`] comment with the reason. Each fixed sleep has one of the
/// [`SLEEP_LABELS`]. Only `test_support.rs` builds a test Remote.
#[test]
fn waits_use_the_wait_limit() {
    #[derive(Default)]
    struct Hits {
        limits: Vec<String>,
        sleeps: Vec<String>,
        test_remotes: Vec<String>,
    }
    fn visit(dir: &std::path::Path, hits: &mut Hits) {
        for entry in std::fs::read_dir(dir).expect("read the folder") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                visit(&path, hits);
                continue;
            }
            if path.ends_with(file!()) {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let Some(stem) = name.strip_suffix(".rs") else {
                continue;
            };
            let kind = match stem {
                "test_support" => Kind::Helpers,
                "tests" => Kind::Test,
                _ if stem.ends_with("_tests") => Kind::Test,
                _ => Kind::Code,
            };
            let text = std::fs::read_to_string(&path).expect("read the file");
            let Some(test_code) = TestCode::new(&text, kind) else {
                continue;
            };
            let at = |hit: String| format!("{}:{hit}", path.display());
            hits.limits
                .extend(test_code.limit_hits(kind).into_iter().map(at));
            hits.sleeps
                .extend(test_code.sleep_hits().into_iter().map(at));
            hits.test_remotes
                .extend(test_code.test_remote_hits(kind).into_iter().map(at));
        }
    }
    let mut hits = Hits::default();
    visit(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut hits,
    );
    let Hits {
        limits,
        sleeps,
        test_remotes,
    } = hits;
    assert!(
        limits.is_empty(),
        "time limits in test code: a wait-until uses test_support::until, until_with, \
         until_async or until_async_within. Outside test_support.rs, WAIT_LIMIT is only for \
         timeout(WAIT_LIMIT, ..) and set_read_timeout(Some(WAIT_LIMIT)) without a loop, or as a \
         Duration limit in real time given to the code under test (pass WAIT_LIMIT itself). Only \
         a limit that the test checks, a time given to the code under test or a limit of a \
         fake gets `{OWN_LIMIT} <reason>` on the line or on the 3 lines above it:\n{}",
        limits.join("\n")
    );
    assert!(
        sleeps.is_empty(),
        "fixed sleeps in test code without a label: a sleep call gets one of these labels \
         with a reason, as the first words of a comment on the line or on the 3 lines \
         above it: `{}`. The reason of `{TIME_FOR}` has the words `{MUST_NOT_COME}` on its \
         line. A wait for a state uses test_support::until. `{SILENCE}` needs `{TIME_FOR}`.\n{}",
        SLEEP_LABELS.join("`, `"),
        sleeps.join("\n")
    );
    assert!(
        test_remotes.is_empty(),
        "a test Remote built outside test_support.rs: use TestDriver::remote, which gives \
         the test Remote WAIT_LIMIT for each wait:\n{}",
        test_remotes.join("\n")
    );
}

#[test]
fn limit_hits_are_found_in_each_form() {
    let count = |text: &str| limit_hits(text, Kind::Test).len();
    // Split over lines, in a `mod` with `#[cfg(test)]`, with a marker for the second one.
    let text = "fn f() {}\n#[cfg(test)]\nmod tests {\n    let w = tokio::time::timeout(\n        \
                Duration::from_secs(1),\n        f,\n    );\n    // Own limit: checked.\n    \
                let end = Instant::now() + Duration::from_secs(2);\n}\n";
    assert_eq!(
        vec!["4: let w = tokio::time::timeout(".to_owned()],
        limit_hits(text, Kind::Code)
    );
    // Only test code counts.
    assert_eq!(
        0,
        limit_hits("let end = Instant::now() + LIMIT;", Kind::Code).len()
    );
    let text = "#[cfg(test)]\nmod a_tests;\nfn f() { timeout(LIMIT, f) }\n";
    assert_eq!(0, limit_hits(text, Kind::Code).len());
    assert_eq!(1, count("let end = Instant::now() + LIMIT;"));
    // The shared limit, also with its path.
    assert_eq!(0, count("timeout(crate::test_support::WAIT_LIMIT, f)"));
    assert_eq!(0, count("timeout(WAIT_LIMIT, f)"));
    assert_eq!(1, count("if t.elapsed() > LIMIT && x {"));
    assert_eq!(0, count("s.set_read_timeout(Some(WAIT_LIMIT))"));
    // A deadline from the shared limit only in the helpers, also with a marker.
    assert_eq!(
        vec!["1: let end = Instant::now() + WAIT_LIMIT; (use test_support::until)".to_owned()],
        limit_hits("let end = Instant::now() + WAIT_LIMIT;", Kind::Test)
    );
    let text = "// Own limit: a reason.\nlet end = Instant::now() + WAIT_LIMIT;";
    assert_eq!(1, count(text));
    assert_eq!(
        0,
        limit_hits("let end = Instant::now() + WAIT_LIMIT;", Kind::Helpers).len()
    );
    assert_eq!(
        0,
        limit_hits("if t.elapsed() > WAIT_LIMIT {", Kind::Helpers).len()
    );
    let text = "#[cfg(test)]\nmod tests {\nlet end = Instant::now() + WAIT_LIMIT;\n}\n";
    assert_eq!(1, limit_hits(text, Kind::Code).len());
    assert_eq!(1, count("timeout(WAIT_LIMIT_2, f)"));
    // A setting with `timeout` in its name, and a call after a word or a comment.
    assert_eq!(0, count("quick_http_with_timeout(Duration::from_secs(5))"));
    assert_eq!(1, count("return timeout(LIMIT, f)"));
    assert_eq!(1, count("x // the end\ntimeout(LIMIT, f)"));
    // The other forms. A check of a time in an `assert` is no limit.
    assert_eq!(1, count("timeout_at(end, f)"));
    assert_eq!(1, count("s.set_read_timeout(Some(LIMIT))"));
    assert_eq!(1, count("if start.elapsed() > LIMIT {"));
    assert_eq!(0, count("assert!(\n    start.elapsed() > LIMIT,\n);"));
    // Comments are no code; a `//` in a string is.
    assert_eq!(0, count("// a timeout (Windows)."));
    assert_eq!(
        1,
        count("let u = \"http://a\"; let w = timeout(LIMIT, f); // timeout(")
    );
    // The shared limit only as the whole operand; `>=` too.
    assert_eq!(1, count("timeout(WAIT_LIMIT / 10, f)"));
    assert_eq!(1, count("let end = Instant::now() + WAIT_LIMIT - d;"));
    assert_eq!(
        vec!["1: if t.elapsed() >= WAIT_LIMIT { (use test_support::until)".to_owned()],
        limit_hits("if t.elapsed() >= WAIT_LIMIT {", Kind::Test)
    );
    // `timeout_at` gives one hit, also for its deadline.
    assert_eq!(
        vec![
            "1: timeout_at(Instant::now() + WAIT_LIMIT, f) (use timeout(WAIT_LIMIT, ..))"
                .to_owned()
        ],
        limit_hits("timeout_at(Instant::now() + WAIT_LIMIT, f)", Kind::Test)
    );
    assert_eq!(1, count("timeout_at(Instant::now() + LIMIT, f)"));
    assert_eq!(
        0,
        limit_hits("timeout_at(Instant::now() + WAIT_LIMIT, f)", Kind::Helpers).len()
    );
    // A name with `assert` in it is no `assert`.
    assert_eq!(1, count("while !asserted && t.elapsed() > LIMIT {"));
    // A marker needs a reason.
    assert_eq!(1, count("// Own limit:\ntimeout(LIMIT, f)"));
    // A marker 4 lines above does not count.
    assert_eq!(1, count("// Own limit: far.\n\n\n\ntimeout(LIMIT, f)"));
    // The line of a hit after a char of more than one byte.
    assert_eq!(
        vec!["2: timeout(LIMIT, f)".to_owned()],
        limit_hits("let s = \"é\";\ntimeout(LIMIT, f)", Kind::Test)
    );
    // `pub` and comments between the cfg and the `mod`.
    let text = "#[cfg(test)]\n/// Tests.\n\npub(super) mod tests {\ntimeout(LIMIT, f)\n}\n";
    assert_eq!(1, limit_hits(text, Kind::Code).len());
    // A `#[cfg(test)]` helper or `mod` file above the test `mod` is not test code; a `mod` on
    // the same line is.
    let text = "#[cfg(test)]\nmod a_tests;\n#[cfg(test)]\nfn helper() { timeout(LIMIT, f) }\n\n    \
                #[cfg(test)] mod tests {\ntimeout(LIMIT, f)\n}\n";
    assert_eq!(
        vec!["7: timeout(LIMIT, f)".to_owned()],
        limit_hits(text, Kind::Code)
    );
}

#[test]
fn sleep_hits_need_a_label() {
    let count = |text: &str| sleep_hits(text, Kind::Test).len();
    // Each label with a reason, on the line or up to 3 lines above it.
    for label in SLEEP_LABELS {
        let reason = if label == TIME_FOR {
            "texts that must not come."
        } else {
            "a reason."
        };
        let text = format!("{label} {reason}\nlet a = 1;\nlet b = 2;\nsleep(D).await;");
        assert_eq!(0, count(&text), "{label}");
        assert_eq!(
            0,
            count(&format!("sleep(D).await; {label} {reason}")),
            "{label}"
        );
        // A label needs a reason.
        assert_eq!(1, count(&format!("{label}\nsleep(D).await;")), "{label}");
    }
    // A missing label, also on the lines of a test `mod`.
    assert_eq!(
        vec!["1: tokio::time::sleep(D).await;".to_owned()],
        sleep_hits("tokio::time::sleep(D).await;", Kind::Test)
    );
    assert_eq!(1, count("// The reason.\nstd::thread::sleep(D);"));
    let text = "fn f() { sleep(D) }\n#[cfg(test)]\nmod tests {\n    sleep(D).await;\n}\n";
    assert_eq!(
        vec!["4: sleep(D).await;".to_owned()],
        sleep_hits(text, Kind::Code)
    );
    // A label 4 lines above does not count; a label in a doc comment or after other words
    // does not count.
    assert_eq!(1, count("// Fake delay: far.\n\n\n\nsleep(D).await;"));
    assert_eq!(1, count("/// Fake delay: a doc.\nsleep(D).await;"));
    assert_eq!(1, count("// A Fake delay: late.\nsleep(D).await;"));
    // The reason of `// Time for ` needs the words "that must not come" on its line.
    assert_eq!(1, count("// Time for a removal.\nsleep(D).await;"));
    assert_eq!(
        1,
        count("// Time for a removal that must not\n// come.\nsleep(D).await;")
    );
    // Other names and a sleep in a comment are no hits.
    assert_eq!(0, count("sleep_until(end).await;"));
    assert_eq!(0, count("x_sleep(D).await;"));
    assert_eq!(0, count("tokio::time::pause();"));
    assert_eq!(0, count("// sleep(D).await;"));
    assert_eq!(0, count("let a = 1; // then sleep(D)"));
    // A definition is no call; a sleep in it is.
    assert_eq!(0, count("async fn sleep(d: Duration) {}"));
    assert_eq!(
        0,
        count("async fn wait() {\n    // Fake delay: a reason.\n    sleep(D).await;\n}")
    );
    assert_eq!(1, count("fn wait() {\n    sleep(D);\n}"));
}

#[test]
fn silence_needs_the_time_for_label() {
    let count = |text: &str| sleep_hits(text, Kind::Test).len();
    assert_eq!(
        0,
        count("// Time for events that must not come.\nremote.expect_silence(D).await;")
    );
    assert_eq!(
        1,
        count("// Fake delay: a reason.\nremote.expect_silence(D).await;")
    );
    assert_eq!(1, count("remote.expect_silence(D).await;"));
    // The reason needs the words "that must not come"; a definition is no call.
    assert_eq!(
        1,
        count("// Time for a removal.\nremote.expect_silence(D).await;")
    );
    assert_eq!(0, count("async fn expect_silence(d: Duration) {}"));
}

#[test]
fn test_remotes_are_built_only_in_the_helpers() {
    let text = "let r = TestRemote::connect(addr).await;\n\
                let r = ucr_integration_testing::TestRemote::builder(addr);\n";
    assert_eq!(
        vec![
            "1: let r = TestRemote::connect(addr).await;".to_owned(),
            "2: let r = ucr_integration_testing::TestRemote::builder(addr);".to_owned(),
        ],
        test_remote_hits(text, Kind::Test)
    );
    assert_eq!(Vec::<String>::new(), test_remote_hits(text, Kind::Helpers));
    // In product code, only the test `mod` is checked.
    let text = "fn f() { TestRemote::connect(a) }\n#[cfg(test)]\nmod tests {\n    \
                TestRemote::connect(a);\n}\n";
    assert_eq!(
        vec!["4: TestRemote::connect(a);".to_owned()],
        test_remote_hits(text, Kind::Code)
    );
    // Other builders are no hits.
    assert_eq!(
        Vec::<String>::new(),
        test_remote_hits("Integration::builder(metadata)", Kind::Test)
    );
}
