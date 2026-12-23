// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What a fixed secret looks like in source code.

use crate::source::{Located, Token};

/// The last word of a name that holds a secret: `password`, `jwt_secret`,
/// `SIGNING_SECRET`. A name that goes on after it, `secret_name` or
/// `token_type`, is about a secret and is none.
const SECRETS: &[&str] = &[
    "secret",
    "secrets",
    "password",
    "passwd",
    "passphrase",
    "salt",
    "pepper",
    "seed",
    "hmac",
    "dek",
    "kek",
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
/// it, one with a place for something else is made of other values, the
/// registered names of protocols are public, and the name of a file says where
/// the value is.
fn is_value(text: &str) -> bool {
    let is_registered = text.starts_with("urn:") || text.starts_with("type.googleapis.com/");
    let is_file = [".key", ".pem", ".crt", ".token"]
        .iter()
        .any(|kind| text.ends_with(kind));
    !text.is_empty() && !text.contains('{') && !is_registered && !is_file
}

/// `[7; 32]`, `[7u8; 32]`: as many bytes as a key has, all the same.
fn is_key_of_one_byte(tokens: &[Located]) -> bool {
    let token = |i: usize| tokens.get(i).map(|t| &t.token);
    let number = |i: usize| {
        token(i)
            .and_then(Token::word)
            .filter(|word| word.starts_with(|c: char| c.is_ascii_digit()))
    };
    token(0).is_some_and(|t| t.is('['))
        && number(1).is_some()
        && token(2).is_some_and(|t| t.is(';'))
        && matches!(number(3), Some("16" | "24" | "32" | "48" | "64"))
        && token(4).is_some_and(|t| t.is(']'))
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
            Token::Word(name) if name == "var" || name == "var_os" => {
                if let Some((variable, value)) = fallback(rest) {
                    let what = format!("without the variable {variable} the value is \"{value}\"");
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
/// `const X: &[u8] = b"..";`, `x: "..".to_string(),`, `x: Some("..".into())`.
fn assigned(tokens: &[Located], i: usize) -> Option<String> {
    let is = |i: usize, sign| tokens.get(i).is_some_and(|t| t.token.is(sign));
    let before = i.checked_sub(1).and_then(|i| tokens[i].token.word());
    let mut at = i + 1;
    // `a::b` and `a == b` set nothing.
    if is(at, ':') && !is(at + 1, ':') {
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
    // A buffer that something is written into starts with zeros.
    let is_buffer = before == Some("mut");
    literal(&tokens[at.min(tokens.len())..]).filter(|value| !(is_buffer && value.starts_with('[')))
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
        if is_key_of_one_byte(rest) {
            let byte = rest[1].token.word().unwrap();
            return Some(format!("[{byte}; {}]", rest[3].token.word().unwrap()));
        }
        match &rest.first()?.token {
            Token::Text(text) => {
                // `"..": value` is the name of an entry.
                let is_name = rest.get(1).is_some_and(|t| t.token.is(':'));
                return (is_value(text) && !is_name).then(|| format!("\"{text}\""));
            }
            Token::Sign('&' | '(' | '*' | '!' | ':') => at += 1,
            Token::Word(word)
                if [
                    "Some", "String", "Vec", "vec", "from", "new", "Ok", "Arc", "into",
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
/// if `X` holds a secret.
fn fallback(rest: &[Located]) -> Option<(&str, &str)> {
    let [
        open,
        Located {
            token: Token::Text(variable),
            ..
        },
        close,
        ..,
    ] = rest
    else {
        return None;
    };
    if !(open.token.is('(') && close.token.is(')') && is_secret_variable(variable)) {
        return None;
    }
    // Up to the end of the expression, or of the block that it is the value of.
    let mut depth = 0;
    let end = rest[3..].iter().position(|t| {
        depth += i32::from(t.token.is('{') || t.token.is('(') || t.token.is('['));
        depth -= i32::from(t.token.is('}') || t.token.is(')') || t.token.is(']'));
        depth < 0 || depth == 0 && t.token.is(';')
    });
    let statement = &rest[3..end.map_or(rest.len(), |end| end + 3)];
    let or = statement.iter().position(|t| {
        matches!(
            t.token.word(),
            Some(
                "unwrap_or"
                    | "unwrap_or_else"
                    | "map_or"
                    | "map_or_else"
                    | "Err"
                    | "or"
                    | "or_else"
            )
        )
    })?;
    // `ok_or` and `expect` are other words: what they have is a message.
    let value = statement[or..].iter().find_map(|t| match &t.token {
        Token::Text(text) if is_value(text) && !text.contains(' ') => Some(text),
        _ => None,
    })?;
    Some((variable, value))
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
