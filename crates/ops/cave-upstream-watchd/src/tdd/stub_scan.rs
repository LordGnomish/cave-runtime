// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Stub scanner — counts `todo!()` / `unimplemented!()` macro invocations in
//! the implementation files of a branch.
//!
//! Rule 4 of README.md says **no stubs**, and names these two. `unreachable!()`
//! says that a branch cannot be reached, and is none. The scan
//! is whole-file (it does not diff against base) on purpose: stubs that
//! were already present before the branch are still stubs that the
//! Charter gate should refuse to ship.

use std::path::{Path, PathBuf};

use crate::tdd::classifier::{FileKind, classify_file};
use crate::tdd::git_inspector::{GitError, GitInspector};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StubKind {
    Todo,
    Unimplemented,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StubFinding {
    pub path: PathBuf,
    pub line: usize,
    pub kind: StubKind,
    pub snippet: String,
}

/// Scan the impl files touched on `branch` (relative to `base`) for stub
/// macros, reading the *post-branch* content of each file.
///
/// `inspector` is used in two ways:
///   1. enumerate commits in the range to find which files were touched;
///   2. read each touched file at `branch` tip.
pub fn scan_stubs<I: GitInspector + ?Sized>(
    inspector: &I,
    base: &str,
    branch: &str,
) -> Result<Vec<StubFinding>, GitError> {
    let commits = inspector.commits_between(base, branch)?;
    let mut touched: Vec<PathBuf> = Vec::new();
    for c in &commits {
        for f in &c.files {
            if classify_file(&f.path) == FileKind::Impl && !touched.contains(&f.path) {
                touched.push(f.path.clone());
            }
        }
    }

    let mut findings = Vec::new();
    for path in touched {
        let body = match inspector.read_at_commit(branch, &path)? {
            Some(b) => b,
            None => continue, // file deleted by the time we look — skip
        };
        scan_body(&path, &body, &mut findings);
    }
    Ok(findings)
}

/// Scan a single file's contents on disk. Public so the pre-commit hook can
/// reuse the parser without going through git.
pub fn scan_path<P: AsRef<Path>>(path: P) -> std::io::Result<Vec<StubFinding>> {
    let path = path.as_ref();
    let body = std::fs::read_to_string(path)?;
    let mut findings = Vec::new();
    scan_body(path, &body, &mut findings);
    Ok(findings)
}

fn scan_body(path: &Path, body: &str, out: &mut Vec<StubFinding>) {
    // Mask string-literal contents over the whole body first so the
    // `in_str` state is tracked across newlines (Rust permits multi-line
    // strings; per-line masking would let line 2 of a string literal leak
    // its `todo!()` into the scan). The masker replaces every in-string
    // byte with a space; the original `body` is still used to print the
    // human-readable snippet.
    let masked_body = strip_string_literals(body);
    let original_lines: Vec<&str> = body.lines().collect();

    for (idx, masked_line) in masked_body.lines().enumerate() {
        // Drop trailing `// ...` comments + doc-comments. (Block comments
        // `/* ... */` are not stripped — the false-positive rate is
        // negligible because block-comment usage in production Rust is
        // rare and the gate's safe failure mode is over-report anyway.)
        let code = match masked_line.split_once("//") {
            Some((before, _)) => before,
            None => masked_line,
        };
        let original_line = original_lines.get(idx).copied().unwrap_or("");
        if original_line.trim_start().starts_with("///")
            || original_line.trim_start().starts_with("//!")
        {
            continue;
        }
        let stripped = code.trim();

        for (kind, needle) in [
            (StubKind::Todo, "todo!("),
            (StubKind::Unimplemented, "unimplemented!("),
        ] {
            if stripped.contains(needle) {
                out.push(StubFinding {
                    path: path.to_path_buf(),
                    line: idx + 1,
                    kind,
                    snippet: original_line.trim().to_string(),
                });
            }
        }
    }
}

/// Replace every string literal with spaces (length-preserving), so that a
/// `contains` check sees only what is code. It knows `"..."` with its escapes,
/// raw strings with any number of `#`, and a quote as a character, `'"'`. What
/// follows `//` goes too, and a quote in it begins nothing. Line breaks stay, so
/// that lines keep their numbers.
pub(crate) fn strip_string_literals(src: &str) -> String {
    let chars: Vec<char> = src.chars().collect();
    let mut out = String::with_capacity(src.len());
    let mut at = 0;
    while at < chars.len() {
        let end = end_of_literal(&chars, at);
        for c in &chars[at..end] {
            out.push(if *c == '\n' { '\n' } else { ' ' });
        }
        if end == at {
            out.push(chars[at]);
        }
        at = end.max(at + 1);
    }
    out
}

/// Whether two states of a Rust file differ only in comments after `//` and in
/// white space between words. A string counts with all that is in it.
pub(crate) fn has_the_same_code(before: &str, after: &str) -> bool {
    code_of(before) == code_of(after)
}

fn code_of(src: &str) -> String {
    let chars: Vec<char> = src.chars().collect();
    let mut out = String::with_capacity(src.len());
    let mut at = 0;
    while at < chars.len() {
        let end = end_of_literal(&chars, at).max(at + 1);
        if chars[at].is_whitespace() || (chars[at] == '/' && end > at + 1) {
            if !out.is_empty() && !out.ends_with(' ') {
                out.push(' ');
            }
        } else {
            out.extend(&chars[at..end]);
        }
        at = end;
    }
    out.trim_end().to_string()
}

/// Where the literal that begins at `at` ends, or `at` if none begins there.
fn end_of_literal(chars: &[char], at: usize) -> usize {
    let is = |i: usize, c: char| chars.get(i) == Some(&c);
    match chars[at] {
        '"' => end_after(chars, at + 1, '"'),
        '/' if is(at + 1, '/') => {
            let rest = chars[at..].iter().position(|c| *c == '\n');
            rest.map_or(chars.len(), |length| at + length)
        }
        // `'x'` and `'\n'`, but not the lifetime `'x`.
        '\'' if is(at + 1, '\\') => end_after(chars, at + 1, '\''),
        '\'' if is(at + 2, '\'') => at + 3,
        'r' if !begins_in_a_name(chars, at) => {
            let marks = chars[at + 1..].iter().take_while(|c| **c == '#').count();
            if !is(at + 1 + marks, '"') {
                return at;
            }
            let mut i = at + 2 + marks;
            while i < chars.len() {
                if is(i, '"') && (1..=marks).all(|n| is(i + n, '#')) {
                    return i + 1 + marks;
                }
                i += 1;
            }
            i
        }
        _ => at,
    }
}

/// `br"..."` and `cr"..."` are raw strings, the `r` of `for` is not.
fn begins_in_a_name(chars: &[char], at: usize) -> bool {
    let in_name = |i: usize| chars[i].is_alphanumeric() || chars[i] == '_';
    let first = (0..at).rev().take_while(|i| in_name(*i)).last();
    first.is_some_and(|first| !(first + 1 == at && matches!(chars[first], 'b' | 'c')))
}

/// The place after the `close` that no backslash stands before.
fn end_after(chars: &[char], mut at: usize, close: char) -> usize {
    while at < chars.len() && chars[at] != close {
        at += if chars[at] == '\\' { 2 } else { 1 };
    }
    (at + 1).min(chars.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_todo_macro() {
        let body = "fn foo() { todo!(\"later\") }\n";
        let mut out = Vec::new();
        scan_body(Path::new("x.rs"), body, &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].kind, StubKind::Todo);
        assert_eq!(out[0].line, 1);
    }

    #[test]
    fn finds_unimplemented_and_not_unreachable() {
        let body = "
fn a() { unimplemented!() }
fn b(x: i32) -> i32 {
    match x {
        _ => unreachable!(\"hot path\"),
    }
}
";
        let mut out = Vec::new();
        scan_body(Path::new("x.rs"), body, &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].kind, StubKind::Unimplemented);
    }

    #[test]
    fn ignores_comment_mentions() {
        let body = "// remember: todo!() is bad\nfn ok() {}\n";
        let mut out = Vec::new();
        scan_body(Path::new("x.rs"), body, &mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn ignores_doc_comments() {
        let body = "/// We use todo!() as a placeholder in docs\nfn ok() {}\n";
        let mut out = Vec::new();
        scan_body(Path::new("x.rs"), body, &mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn ignores_trailing_comment_with_macro_name() {
        let body = "fn ok() {} // todo!() one day\n";
        let mut out = Vec::new();
        scan_body(Path::new("x.rs"), body, &mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn finds_macro_with_args() {
        let body = "fn x() { todo!(\"msg: {} {}\", 1, 2); }\n";
        let mut out = Vec::new();
        scan_body(Path::new("x.rs"), body, &mut out);
        assert_eq!(out.len(), 1);
    }

    // ── string-literal false-positive suppression ────────────────────

    #[test]
    fn quoted_macro_name_in_string_literal_is_not_flagged() {
        // The scanner's own lookup table contains `"todo!("` as a literal.
        // That must not register as a real stub call.
        let body = r#"
let needles = [("Todo", "todo!("), ("Unimpl", "unimplemented!("), ("Unr", "unreachable!(")];
"#;
        let mut out = Vec::new();
        scan_body(Path::new("x.rs"), body, &mut out);
        assert!(out.is_empty(), "false positives: {out:?}");
    }

    #[test]
    fn eprintln_with_quoted_macro_mention_not_flagged() {
        let body = "fn warn() { eprintln!(\"don't use todo!() here\"); }\n";
        let mut out = Vec::new();
        scan_body(Path::new("x.rs"), body, &mut out);
        assert!(out.is_empty(), "{out:?}");
    }

    #[test]
    fn real_macro_call_still_flagged_when_quoted_mentions_present_elsewhere() {
        let body = "fn x() { eprintln!(\"checks todo!()\"); todo!() }\n";
        let mut out = Vec::new();
        scan_body(Path::new("x.rs"), body, &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].kind, StubKind::Todo);
    }

    #[test]
    fn multiline_string_literal_masks_inner_macro_calls() {
        // Rust permits raw multi-line strings. A whole-body masker must
        // track `in_str` across newlines or the inner lines leak.
        let body = r#"let s = "
fn fake() { todo!() }
fn other() { unimplemented!() }
"; let x = 1;
"#;
        let mut out = Vec::new();
        scan_body(Path::new("x.rs"), body, &mut out);
        assert!(out.is_empty(), "leaked from multi-line string: {out:?}");
    }

    #[test]
    fn escaped_quote_inside_string_does_not_close_string() {
        // `"a\"todo!("` is one literal containing `a"todo!(` — must not
        // be flagged as a real call. The escape-aware peeler keeps the
        // `in_str` state true past the `\"` so `todo!(` stays masked.
        let body = "let s = \"escaped \\\"todo!(\\\" inside\"; let y = 1;\n";
        let mut out = Vec::new();
        scan_body(Path::new("x.rs"), body, &mut out);
        assert!(out.is_empty(), "{out:?}");
    }

    #[test]
    fn strip_string_literals_basic() {
        assert_eq!(
            strip_string_literals(r#"a + "hello" + b"#),
            r#"a +         + b"#
        );
    }

    #[test]
    fn strip_string_literals_preserves_outside() {
        let s = strip_string_literals(r#"foo("x") + bar"#);
        assert!(s.contains("foo"));
        assert!(s.contains("bar"));
        assert!(!s.contains("x"));
    }
}
