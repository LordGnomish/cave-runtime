// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What a fixed secret looks like in source code.

use crate::source::{Located, Token};

/// The last word of a name that holds a secret: `password`, `jwt_secret`,
/// `SIGNING_SECRET`. A name that goes on after it, `secret_name` or
/// `token_type`, is about a secret and is none.
const SECRETS: &[&str] = &[
    "secret",
    "password",
    "passwd",
    "passphrase",
    "salt",
    "pepper",
    "seed",
    "hmac",
    "dek",
    "kek",
    "token",
];

/// The word before a last `key` that makes it a secret one. `key` alone is
/// mostly the name of an entry in a map.
const KEYS: &[&str] = &[
    "secret",
    "private",
    "signing",
    "encryption",
    "master",
    "root",
    "hmac",
    "jwt",
    "api",
    "session",
    "shared",
    "symmetric",
    "sealing",
    "unseal",
];

/// Functions whose argument is a key or a seed.
const TAKES_A_KEY: &[&str] = &[
    "from_secret",
    "new_from_slice",
    "from_seed",
    "seed_from_u64",
    "from_pkcs8",
    "from_pkcs8_pem",
    "from_rsa_pem",
    "from_ec_pem",
    "from_ed_pem",
];

/// Types that are made of a key.
const MADE_OF_A_KEY: &[&str] = &[
    "AuthEngine",
    "TokenStore",
    "SigningKey",
    "SecretKey",
    "UnboundKey",
    "HmacKey",
];

/// What people write into a text that they mean to replace later.
const PROVISIONAL: &[&str] = &[
    "dev", "test", "demo", "default", "example", "insecure", "dummy",
];
const WHAT_FOR: &[&str] = &[
    "secret", "key", "password", "passwd", "token", "salt", "seed",
];

fn words(name: &str) -> Vec<String> {
    let lower = name.to_lowercase();
    let parts = lower.split(|c: char| !c.is_alphanumeric());
    parts
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect()
}

pub fn holds_a_secret(name: &str) -> bool {
    let words = words(name);
    let words: Vec<_> = words.iter().map(String::as_str).collect();
    match words.as_slice() {
        [.., kind, "key" | "keys"] => KEYS.contains(kind),
        [.., last] => SECRETS.contains(last),
        [] => false,
    }
}

/// `some-dev-secret`, `test_key`, `change-me`, `..-change-in-production`.
fn is_provisional(text: &str) -> bool {
    // A sentence is a message, not a value.
    if text.contains(' ') {
        return false;
    }
    let words = words(text);
    let words: Vec<_> = words.iter().map(String::as_str).collect();
    let next_to = |one: &str, two: &str| words.windows(2).any(|pair| pair == [one, two]);
    // To the end: `default_key_type` is the name of something else.
    let is_a_secret_after = |i: usize| {
        let rest = &words[i + 1..];
        !rest.is_empty() && rest.iter().all(|word| WHAT_FOR.contains(word))
    };
    let mut marks = (0..words.len()).filter(|i| PROVISIONAL.contains(&words[*i]));
    marks.any(is_a_secret_after)
        || next_to("change", "me")
        || next_to("in", "production")
        || words.contains(&"changeme")
}

/// A text that can be the value of a secret. An empty one is the absence of
/// it, `${..}` and `{{..}}` stand for something else, the registered names of
/// protocols are public, and `X_SECRET` is the variable that has the value.
fn is_value(text: &str) -> bool {
    let is_registered = text.starts_with("urn:") || text.starts_with("type.googleapis.com/");
    let is_place = text.starts_with("${") || text.starts_with("{{");
    let in_capitals = |c: char| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_';
    let is_variable =
        text.contains('_') && text.chars().all(in_capitals) && is_secret_variable(text);
    !text.is_empty() && !is_registered && !is_place && !is_variable
}

/// Bytes that are written here: `[7; 32]`, `[7u8; KEY_LEN]`, or a list of as
/// many as a key has.
fn bytes(tokens: &[Located]) -> Option<String> {
    let token = |i: usize| tokens.get(i).map(|t| &t.token);
    let is = |i: usize, sign| token(i).is_some_and(|t| t.is(sign));
    let word = |i: usize| token(i).and_then(Token::word);
    let number = |i| word(i).filter(|word| word.starts_with(|c: char| c.is_ascii_digit()));
    if !is(0, '[') {
        return None;
    }
    let first = number(1)?;
    if is(2, ';') && is(4, ']') {
        let count = word(3)?;
        let is_name = number(3).is_none();
        let is_key = is_name || matches!(count, "16" | "24" | "32" | "48" | "64");
        return is_key.then(|| format!("[{first}; {count}]"));
    }
    let count = (1..)
        .step_by(2)
        .take_while(|i| number(*i).is_some())
        .take_while(|i| is(*i + 1, ',') || is(*i + 1, ']'))
        .count();
    let ends = is(2 * count, ']') || is(2 * count + 1, ']');
    (count >= 16 && ends).then(|| format!("a list of {count} bytes"))
}

/// Something in the source that has to come from outside: the line, and what
/// is wrong with it.
#[derive(Debug, PartialEq, Eq)]
pub struct Finding {
    pub line: usize,
    pub what: String,
}

pub fn findings(tokens: &[Located]) -> Vec<Finding> {
    let mut found = Vec::new();
    let mut add = |line: usize, what: String| found.push(Finding { line, what });
    for (i, located) in tokens.iter().enumerate() {
        let rest = &tokens[i + 1..];
        match &located.token {
            Token::Text(text) if is_provisional(text) => {
                add(located.line, format!("the text \"{text}\""));
            }
            // An entry of `json!({"password": ".."})`.
            Token::Text(name)
                if holds_a_secret(name) && rest.first().is_some_and(|t| t.token.is(':')) =>
            {
                if let Some(value) = literal(&rest[1..]) {
                    add(located.line, format!("\"{name}\" is {value}"));
                }
            }
            Token::Word(name) if name == "var" || name == "var_os" => {
                if let Some((variable, value)) = fallback(rest) {
                    let what = format!("without the variable {variable} the value is {value}");
                    add(located.line, what);
                }
            }
            Token::Word(name) => {
                let value = assigned(tokens, i).filter(|_| holds_a_secret(name));
                if let Some(value) = value {
                    add(located.line, format!("`{name}` is {value}"));
                } else if let Some(value) = argument(tokens, i) {
                    add(located.line, format!("`{name}` gets {value}"));
                }
            }
            _ => {}
        }
    }
    found
}

/// What the name at `i` is set to, if that is written here: `let x = "..";`,
/// `const X: &[u8] = b"..";`, `x: "..".to_string(),`, `fn x() -> String { ".." }`,
/// and the attribute of a field, `#[arg(default_value = "..")] x: String`.
fn assigned(tokens: &[Located], i: usize) -> Option<String> {
    let is = |i: usize, sign| tokens.get(i).is_some_and(|t| t.token.is(sign));
    let before = i.checked_sub(1).and_then(|i| tokens[i].token.word());
    let mut at = i + 1;
    if before == Some("fn") {
        while at < tokens.len() && !is(at, '{') && !is(at, ';') {
            at += 1;
        }
        // Only what is the whole of the function.
        return is(at, '{').then(|| literal(&tokens[at + 1..])).flatten();
    }
    // `a::b` and `a == b` set nothing.
    if is(at, ':') && !is(at + 1, ':') {
        if let Some(value) = default_of_field(&tokens[..i]) {
            return Some(value);
        }
        at += 1;
        if matches!(before, Some("let" | "mut" | "const" | "static")) {
            while at < tokens.len() && !is(at, '=') && !(is(at, ';') && !in_brackets(tokens, i, at))
            {
                at += 1;
            }
            at += 1;
        }
    } else if is(at, '=') && !is(at + 1, '=') && !is(at + 1, '>') {
        at += 1;
    } else {
        return None;
    }
    let value = expression(&tokens[at.min(tokens.len())..]);
    // A buffer that something is written into starts with zeros.
    let is_buffer = before == Some("mut");
    literal(value)
        .filter(|value| !(is_buffer && value.starts_with('[')))
        .or_else(|| alternative(value))
}

/// The default in the attributes that end `tokens`, if a field follows them.
fn default_of_field(tokens: &[Located]) -> Option<String> {
    let is_pub = tokens.last().is_some_and(|t| t.token.word() == Some("pub"));
    let tokens = &tokens[..tokens.len() - usize::from(is_pub)];
    if !tokens.last()?.token.is(']') {
        return None;
    }
    let start = tokens.iter().rposition(|t| t.token.is('#'))?;
    let mut words = tokens[start..].iter().enumerate();
    let (at, _) =
        words.find(|(_, t)| matches!(t.token.word(), Some("default_value" | "default_value_t")))?;
    let value = tokens[start..].get(at + 2..)?;
    literal(value)
}

/// `tokens` up to the end of the expression they begin with.
fn expression(tokens: &[Located]) -> &[Located] {
    let mut depth = 0;
    let end = tokens.iter().position(|t| {
        depth += i32::from(t.token.is('{') || t.token.is('(') || t.token.is('['));
        depth -= i32::from(t.token.is('}') || t.token.is(')') || t.token.is(']'));
        depth < 0 || depth == 0 && (t.token.is(';') || t.token.is(','))
    });
    &tokens[..end.unwrap_or(tokens.len())]
}

/// A value that an expression may have besides others: what `unwrap_or` and its
/// like have, a branch of `if`, an arm of `match`.
fn alternative(tokens: &[Located]) -> Option<String> {
    let is = |i: usize, sign| tokens.get(i).is_some_and(|t| t.token.is(sign));
    let word = |i: usize| tokens.get(i).and_then(|t| t.token.word());
    let is_fallback = |i: usize| {
        let others = [
            "unwrap_or",
            "unwrap_or_else",
            "map_or",
            "map_or_else",
            "or",
            "or_else",
        ];
        word(i).is_some_and(|word| others.contains(&word))
    };
    // What is in the arguments of another call or in the fields of a struct is
    // a part of the value and not the value.
    let mut closed_at = 0;
    (1..tokens.len()).find_map(|i| {
        if i < closed_at {
            return None;
        }
        let is_call = is(i, '(') && !is_fallback(i - 1);
        let is_struct = is(i, '{')
            && word(i - 1).is_some_and(|word| word.starts_with(|c: char| c.is_uppercase()));
        if is_call || is_struct {
            closed_at = i + 1 + end_of_brackets(&tokens[i + 1..]);
            return None;
        }
        let argument = is(i, '(');
        // `unwrap_or_else(|_| "..")`, and not the `|` before the name.
        let closure = is(i, '|')
            && (i.saturating_sub(3)..i).any(|open| is(open, '(') && is_fallback(open.max(1) - 1));
        let arm = is(i, '>') && is(i - 1, '=');
        let opens_match = (0..i).any(|at| word(at) == Some("match"));
        let branch =
            is(i, '{') && !opens_match && (word(0) == Some("if") || word(i - 1) == Some("else"));
        (argument || closure || arm || branch)
            .then(|| literal(&tokens[i + 1..]))
            .flatten()
    })
}

/// Where the bracket ends that `tokens` are the inside of.
fn end_of_brackets(tokens: &[Located]) -> usize {
    let mut depth = 0;
    let end = tokens.iter().position(|t| {
        depth += i32::from(t.token.is('{') || t.token.is('(') || t.token.is('['));
        depth -= i32::from(t.token.is('}') || t.token.is(')') || t.token.is(']'));
        depth < 0
    });
    end.unwrap_or(tokens.len())
}

fn in_brackets(tokens: &[Located], from: usize, to: usize) -> bool {
    let count = |sign| tokens[from..to].iter().filter(|t| t.token.is(sign)).count();
    count('[') > count(']')
}

/// The value at the start of `tokens`, below what may be around it.
fn literal(tokens: &[Located]) -> Option<String> {
    let mut at = 0;
    loop {
        let rest = &tokens[at.min(tokens.len())..];
        if let Some(bytes) = bytes(rest) {
            return Some(bytes);
        }
        match &rest.first()?.token {
            Token::Text(text) => {
                // `"..": value` is the name of an entry.
                let is_name = rest.get(1).is_some_and(|t| t.token.is(':'));
                return (is_value(text) && !is_name).then(|| format!("\"{text}\""));
            }
            Token::Sign('&' | '(' | '*' | '!' | ':') => at += 1,
            // What these have is a value in the source as well.
            Token::Word(word)
                if ["hex", "include_str", "include_bytes"].contains(&word.as_str()) =>
            {
                let is_macro = rest.get(1).is_some_and(|t| t.token.is('!'));
                return is_macro.then(|| format!("{word}!(..)"));
            }
            Token::Word(word)
                if [
                    "Some",
                    "String",
                    "Vec",
                    "vec",
                    "from",
                    "new",
                    "Ok",
                    "Arc",
                    "into",
                    "Zeroizing",
                    "SecretString",
                    "SecretBox",
                ]
                .contains(&word.as_str()) =>
            {
                at += 1;
            }
            _ => return None,
        }
    }
}

/// For the tokens after `var`: `("X").unwrap_or_else(|_| "..".to_string())`,
/// if `X`, a text or the name of a constant, is about a secret. What `expect`
/// and `ok_or` have is a message.
fn fallback(rest: &[Located]) -> Option<(&str, String)> {
    let [open, variable, close, statement @ ..] = rest else {
        return None;
    };
    let variable = match &variable.token {
        Token::Text(name) if is_secret_variable(name) => name,
        Token::Word(name) if words(name).iter().any(|word| is_secret_variable(word)) => name,
        _ => return None,
    };
    if !(open.token.is('(') && close.token.is(')')) {
        return None;
    }
    // Of `match var(..) { .. }` the arms belong to it as well.
    let mut depth = 0;
    let end = statement.iter().position(|t| {
        depth += i32::from(t.token.is('{') || t.token.is('(') || t.token.is('['));
        depth -= i32::from(t.token.is('}') || t.token.is(')') || t.token.is(']'));
        depth < 0 || depth == 0 && (t.token.is(';') || t.token.is(','))
    });
    let statement = &statement[..end.unwrap_or(statement.len())];
    Some((variable, alternative(statement)?))
}

fn is_secret_variable(name: &str) -> bool {
    let words = words(name);
    let last = words.last().map(String::as_str);
    holds_a_secret(name) || matches!(last, Some("key" | "token"))
}

/// What a function that takes a key is called with, if that is written here.
fn argument(tokens: &[Located], i: usize) -> Option<String> {
    let name = tokens[i].token.word()?;
    let is = |i: usize, sign| tokens.get(i).is_some_and(|t| t.token.is(sign));
    let next = |i: usize| tokens.get(i).and_then(|t| t.token.word());
    let open = if TAKES_A_KEY.contains(&name) {
        // `fn from_seed(` says what it takes.
        let before = i.checked_sub(1).and_then(|i| tokens[i].token.word());
        (before != Some("fn")).then_some(i + 1)?
    } else {
        let made = MADE_OF_A_KEY.contains(&name) && is(i + 1, ':') && is(i + 2, ':');
        let made = made && matches!(next(i + 3), Some("new" | "from_bytes" | "from"));
        // `hmac::Key::new(algorithm, key)`.
        let ring = name == "Key" && is(i + 1, ':') && next(i + 3) == Some("new");
        (made || ring).then_some(i + 4)?
    };
    if !is(open, '(') {
        return None;
    }
    // The arguments of this call that are written here.
    let mut depth = 0;
    for at in open..tokens.len() {
        depth += i32::from(is(at, '(')) - i32::from(is(at, ')'));
        if depth == 0 {
            return None;
        }
        if depth == 1 && (at == open || is(at, ',')) {
            if let Some(value) = literal(&tokens[at + 1..]) {
                return Some(value);
            }
        }
    }
    None
}
