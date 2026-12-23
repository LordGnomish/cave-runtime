// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Rust source as a list of tokens, without comments and without what is only
//! compiled for tests. As much of the language as the rules need.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Token {
    /// A name, a keyword or a number.
    Word(String),
    /// What is between the quotes, of text and of bytes, as it is written.
    Text(String),
    Sign(char),
}

impl Token {
    pub fn is(&self, sign: char) -> bool {
        *self == Token::Sign(sign)
    }

    pub fn word(&self) -> Option<&str> {
        match self {
            Token::Word(word) => Some(word),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Located {
    pub token: Token,
    pub line: usize,
}

/// The tokens of `source`. Lifetimes and characters are left out.
pub fn tokens(source: &str) -> Vec<Located> {
    let chars: Vec<char> = source.chars().collect();
    let at = |i: usize| chars.get(i).copied().unwrap_or('\0');
    let is_name = |c: char| c.is_alphanumeric() || c == '_';
    let (mut found, mut i, mut line) = (Vec::new(), 0, 1);
    while i < chars.len() {
        let (start, first_line) = (i, line);
        let mut token = None;
        match at(i) {
            '/' if at(i + 1) == '/' => {
                while i < chars.len() && at(i) != '\n' {
                    i += 1;
                }
            }
            '/' if at(i + 1) == '*' => {
                let mut depth = 0;
                loop {
                    match (at(i), at(i + 1)) {
                        ('/', '*') => (depth, i) = (depth + 1, i + 2),
                        ('*', '/') => (depth, i) = (depth - 1, i + 2),
                        _ => i += 1,
                    }
                    if depth == 0 || i >= chars.len() {
                        break;
                    }
                }
            }
            // r"..", r#".."#, br".." and so on.
            'r' | 'b' if raw_hashes(&chars, i).is_some() => {
                let (hashes, open) = raw_hashes(&chars, i).unwrap();
                i = open + 1;
                let end = |i: usize| at(i) == '"' && (1..=hashes).all(|n| at(i + n) == '#');
                while i < chars.len() && !end(i) {
                    i += 1;
                }
                token = Some(Token::Text(
                    chars[open + 1..i.min(chars.len())].iter().collect(),
                ));
                i += 1 + hashes;
            }
            'b' | 'c' if at(i + 1) == '"' => i += 1,
            '"' => {
                i += 1;
                while i < chars.len() && at(i) != '"' {
                    i += if at(i) == '\\' { 2 } else { 1 };
                }
                let text = &chars[start + 1..i.min(chars.len())];
                token = Some(Token::Text(text.iter().collect()));
                i += 1;
            }
            // 'x', '\n', '\u{1f600}', or a lifetime.
            '\'' if at(i + 1) == '\\' => {
                i += 3;
                while i < chars.len() && at(i) != '\'' {
                    i += 1;
                }
                i += 1;
            }
            '\'' if at(i + 2) == '\'' => i += 3,
            c if is_name(c) => {
                while is_name(at(i)) {
                    i += 1;
                }
                token = Some(Token::Word(chars[start..i].iter().collect()));
            }
            c => {
                i += 1;
                if !c.is_whitespace() && c != '\'' {
                    token = Some(Token::Sign(c));
                }
            }
        }
        i = i.min(chars.len());
        line += chars[start..i].iter().filter(|c| **c == '\n').count();
        found.extend(token.map(|token| Located {
            token,
            line: first_line,
        }));
    }
    found
}

/// The number of `#` of a raw text that starts at `i`, and where its quote is.
fn raw_hashes(chars: &[char], i: usize) -> Option<(usize, usize)> {
    let after_b = if chars[i] == 'b' { i + 1 } else { i };
    if chars.get(after_b) != Some(&'r') {
        return None;
    }
    let hashes = chars[after_b + 1..].iter().take_while(|c| **c == '#');
    let hashes = hashes.count();
    let open = after_b + 1 + hashes;
    (chars.get(open) == Some(&'"')).then_some((hashes, open))
}

/// Takes the items below `#[cfg(test)]` and `#[test]` out of `tokens`, and
/// returns the names of the modules among them that have a file of their own.
pub fn take_out_tests(tokens: &mut Vec<Located>) -> Vec<String> {
    let mut modules = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        let Some(end) = attribute_for_tests(&tokens[i..]).map(|length| i + length) else {
            i += 1;
            continue;
        };
        let word = |i: usize| tokens.get(i).and_then(|t: &Located| t.token.word());
        let is = |i: usize, sign| tokens.get(i).is_some_and(|t| t.token.is(sign));
        // The item goes to the `;` or the closing brace that ends it. A `;`
        // in an array type and a brace in a pair of others do not.
        let (mut depth, mut last) = (0_i32, end);
        while last < tokens.len() {
            if word(last) == Some("mod") && is(last + 2, ';') {
                modules.extend(word(last + 1).map(str::to_owned));
            }
            let opens = is(last, '{') || is(last, '(') || is(last, '[');
            let closes = is(last, '}') || is(last, ')') || is(last, ']');
            depth += i32::from(opens) - i32::from(closes);
            let ends = depth == 0 && (is(last, ';') || is(last, '}'));
            // The end of what the item is in, e.g. of a list of fields.
            if ends || depth < 0 || depth == 0 && is(last, ',') {
                break;
            }
            last += 1;
        }
        let keep_last = depth < 0;
        tokens.drain(i..(last + usize::from(!keep_last)).min(tokens.len()));
    }
    modules
}

/// The length of the attribute at the start of `tokens`, if it is `#[test]`,
/// `#[tokio::test]` or `#[cfg(test)]`, also as a part of `all(..)`.
fn attribute_for_tests(tokens: &[Located]) -> Option<usize> {
    if !(tokens[0].token.is('#') && tokens.get(1)?.token.is('[')) {
        return None;
    }
    let mut depth = 0;
    let end = tokens.iter().position(|t| {
        depth += i32::from(t.token.is('[')) - i32::from(t.token.is(']'));
        depth == 0 && t.token.is(']')
    })?;
    let words: Vec<_> = tokens[..end]
        .iter()
        .filter_map(|t| t.token.word())
        .collect();
    let is_test = match words.as_slice() {
        ["test"] | ["tokio", "test", ..] => true,
        ["cfg", rest @ ..] => rest.contains(&"test") && !rest.contains(&"not"),
        _ => false,
    };
    // `any(test, feature = "..")` is compiled for more than tests.
    (is_test && !words.contains(&"any")).then_some(end + 1)
}

/// The product sources below `folder`: every `.rs` file but the ones that only
/// tests have.
pub fn product_sources(folder: &Path) -> Vec<(PathBuf, Vec<Located>)> {
    let mut files = Vec::new();
    collect(folder, &mut files);
    let mut sources = Vec::new();
    let mut only_for_tests = HashSet::new();
    for file in files {
        let mut found = tokens(&fs::read_to_string(&file).unwrap());
        // `mod x;` in lib.rs, main.rs and mod.rs is x.rs beside them, and in
        // y.rs it is y/x.rs.
        let stem = file.file_stem().unwrap().to_str().unwrap();
        let beside = file.parent().unwrap();
        let folder = match stem {
            "lib" | "main" | "mod" => beside.to_owned(),
            other => beside.join(other),
        };
        for module in take_out_tests(&mut found) {
            only_for_tests.insert(folder.join(format!("{module}.rs")));
            only_for_tests.insert(folder.join(module));
        }
        sources.push((file, found));
    }
    sources.retain(|(file, _)| !file.ancestors().any(|part| only_for_tests.contains(part)));
    sources
}

fn collect(folder: &Path, files: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            collect(&path, files);
        } else if path.extension().is_some_and(|kind| kind == "rs") {
            files.push(path);
        }
    }
}
