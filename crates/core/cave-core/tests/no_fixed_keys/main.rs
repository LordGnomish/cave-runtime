// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Looks for keys, passwords, tokens, salts and seeds that are written in a
//! product source, in the shapes that `rules.rs` knows. A value in the source is
//! the same for everybody and known to everybody. A secret comes from
//! `cave_core::secret_key`, from the configuration, or from a random source.
//!
//! What it does not see: a value under a name that says nothing about it, one
//! that is put together from parts or computed from something public, one in a
//! file that is no Rust source, and a check that is missing.
//!
//! `source.rs` reads the sources of all crates without comments and tests, and
//! `rules.rs` says what a fixed secret looks like there.

mod rules;
mod source;

use rules::{Finding, findings, holds_a_secret};
use source::{product_sources, take_out_tests, tokens};
use std::fs;
use std::path::Path;

/// Crates that other branches are changing at the moment. The list goes when
/// those are merged.
const CHANGED_ELSEWHERE: &[&str] = &["cave-cri", "cave-etcd"];

/// What has the shape of a fixed secret and is none: the end of the file, the
/// finding, and why.
const ALLOWED: &[(&str, &str, &str)] = &[
    (
        "cave-core/src/data_dir.rs",
        r#"`SIGNING_KEY` is "jwt.key""#,
        "the name of the file that the key is in",
    ),
    (
        "cave-cli/src/client.rs",
        r#"`GIVE_A_TOKEN` is "set CAVE_TOKEN or --token""#,
        "advice for the user",
    ),
    (
        "cave-cli/src/compat/vault.rs",
        r#"`token` is "self""#,
        "stands for the token that the command is called with",
    ),
    (
        "cave-runbook/src/executor.rs",
        r#"`secret` is "all""#,
        "the name of a secret in a runbook, and `all` is every one",
    ),
    (
        "cave-upstream/src/bin/cave-upstream-watchd.rs",
        r#"`github_token` is "<redacted>""#,
        "what is printed instead of the token",
    ),
    (
        "cave-runtime/src/portal/auth.rs",
        r#"`password` is "admin""#,
        "the two users of a login that is there only with CAVE_DEV_MODE=true",
    ),
    (
        "cave-auth/src/uma/claim_token.rs",
        r#"`FORMAT_OIDC_ID_TOKEN` is "http://openid.net/specs/openid-connect-core-1_0.html#IDToken""#,
        "the registered name of a format",
    ),
    (
        "cave-auth/src/webhook_signature.rs",
        r#"`TOKEN` is "x-gitlab-token""#,
        "the name of the header that the token is in",
    ),
    (
        "cave-gitleaks/src/stopwords.rs",
        r#"the text "changeme""#,
        "a word that the scanner does not report",
    ),
    (
        "cave-secrets/src/detector.rs",
        r#"the text "changeme""#,
        "a word that the scanner does not report",
    ),
];

#[test]
fn no_known_shape_of_a_fixed_secret_is_in_a_product_source() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut seen = 0;
    let mut open = Vec::new();
    let mut unused: Vec<_> = ALLOWED.iter().collect();
    for area in fs::read_dir(&crates).unwrap() {
        for one in fs::read_dir(area.unwrap().path()).unwrap() {
            let folder = one.unwrap().path();
            let name = folder.file_name().unwrap().to_str().unwrap();
            if CHANGED_ELSEWHERE.contains(&name) || !folder.join("src").is_dir() {
                continue;
            }
            for (file, tokens) in product_sources(&folder.join("src")) {
                seen += 1;
                for Finding { line, what } in findings(&tokens) {
                    let is_this = |(end, allowed, _): &(&str, &str, &str)| {
                        file.ends_with(end) && *allowed == what
                    };
                    unused.retain(|entry| !is_this(entry));
                    if !ALLOWED.iter().any(is_this) {
                        let file = file.strip_prefix(&crates).unwrap().display();
                        open.push(format!("{file}:{line}: {what}"));
                    }
                }
            }
        }
    }
    assert!(seen > 1000, "only {seen} sources found");
    assert!(
        open.is_empty(),
        "a secret comes from outside or from a random source (cave_core::secret_key), \
         never from the source:\n{}",
        open.join("\n")
    );
    assert!(unused.is_empty(), "not needed any more: {unused:?}");
}

/// The findings in `source`, without their lines.
fn found(source: &str) -> Vec<String> {
    let mut tokens = tokens(source);
    take_out_tests(&mut tokens);
    findings(&tokens).into_iter().map(|one| one.what).collect()
}

#[test]
fn a_fixed_secret_is_found_in_every_shape() {
    for source in [
        r#"const SIGNING_SECRET: &[u8] = b"some text";"#,
        r#"static API_KEY: &str = "some text";"#,
        r##"let password = r#"some text"#;"##,
        r#"let salt: [u8; 4] = *b"text";"#,
        r#"State { s3_secret_key: "some text".to_string() }"#,
        r#"State { password: Some("some text".into()) }"#,
        r#"State { hmac_secret: String::from("some text") }"#,
        "State { sse_master_key: vec![0u8; 32] }",
        "let seed = [42u8; 32];",
        "SigningKey::from_bytes(&[7; 32])",
        r#"let e = AuthEngine::new("some text");"#,
        r#"Arc::new(TokenStore::new(b"some text"))"#,
        r#"EncodingKey::from_secret("some text".as_bytes())"#,
        r#"HmacSha256::new_from_slice(b"some text")"#,
        r#"hmac::Key::new(hmac::HMAC_SHA256, b"some text")"#,
        r#"env::var("CAVE_X_SECRET").unwrap_or_else(|_| "text".to_string())"#,
        r#"std::env::var("CAVE_X_KEY").unwrap_or("text".into())"#,
        r#"match var("CAVE_X_TOKEN") { Ok(v) => v, Err(_) => "text".into() }"#,
        r#"let token = "some text";"#,
        r#"const ACCESS_TOKEN: &str = "some text";"#,
        r#"Client { api_token: "some text".into() }"#,
        "const SECRET: [u8; 16] = [0x01, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 0xff];",
        "let secret = [7; KEY_LEN];",
        r#"let secret = hex!("00ff");"#,
        r#"const PASSWORD: &str = include_str!("password.txt");"#,
        r#"let seed = *include_bytes!("seed.bin");"#,
        r#"let secret = config.secret.unwrap_or("some text".into());"#,
        r#"let secret = config.secret.clone().unwrap_or_else(|| "some text".to_string());"#,
        r#"State { password: config.password.unwrap_or("some text".into()), other }"#,
        r#"let secret = if dev { "some text" } else { read()? };"#,
        r#"let secret = if set { read()? } else { "some text".into() };"#,
        r#"let secret = match read() { Some(s) => s, None => "some text".into() };"#,
        r#"fn jwt_secret() -> String { "some text".to_string() }"#,
        r#"let s = match env::var("X_SECRET").ok() { Some(v) => v, None => "text".into() };"#,
        r#"let s = env::var(SECRET_VARIABLE).unwrap_or("text".into());"#,
        r#"let s = env::var("X_SECRET").unwrap_or("some text".into());"#,
        r#"struct A { #[arg(long, default_value = "some text")] pub password: String }"#,
        r#"json!({"password": "some text"})"#,
        "let secret = Zeroizing::new(vec![1u8; 32]);",
        r#"let secret = "some {text";"#,
        r#"let secret = "some-text.key";"#,
        r#"f("cave-dev-secret")"#,
        r#"f("change-me")"#,
        r#"f("a-secret-to-change-in-production")"#,
    ] {
        assert_eq!(found(source).len(), 1, "{source}: {:?}", found(source));
    }
}

#[test]
fn what_is_about_a_secret_is_none() {
    for source in [
        r#"let secret = env::var("CAVE_X_SECRET")?;"#,
        r#"let secret = env::var("CAVE_X_SECRET").expect("CAVE_X_SECRET is not set");"#,
        r#"let home = env::var("HOME").unwrap_or_else(|_| "/root".into());"#,
        r#"fn a() -> T { env::var("X_SECRET").expect("no") } fn b() { c.unwrap_or("text") }"#,
        r#"let secret = read().ok_or("no secret")?;"#,
        r#"let secret = read().unwrap_or_else(|| panic!("no secret"));"#,
        r#"let secret = match read() { Some(s) => s, None => return Err("no secret".into()) };"#,
        r#"fn password(&self) -> &str { &self.password }"#,
        r#"fn check(password: &str) -> bool { password.len() > 7 }"#,
        r#"struct A { #[arg(long, default_value = "x")] name: String, password: String }"#,
        r#"json!({"token": token, "password": null})"#,
        r#"let secret = f(a.unwrap_or("some text"));"#,
        r#"let token = Token { kind: if a { "x" } else { "some text" } };"#,
        r#"let token = tokens.next(); let name = "some text";"#,
        "let secret = [a, b];",
        r#"env::var("X_SECRET").unwrap_or_else(|e| panic!("no secret: {e}"))"#,
        r#"const WEBHOOK_SECRET: &str = "CAVE_WEBHOOK_SECRET";"#,
        r#"const TOKEN_TYPE: &str = "Bearer";"#,
        r#"Reference { secret_name: "kafka-credentials".into() }"#,
        r#"Config { password: String::new(), secret: "".into() }"#,
        r#"let secret = format!("{a}-{b}");"#,
        r#"if password == "x" {}"#,
        r#"match kind { Kind::Secret => "secret", Kind::Password => "password" }"#,
        "let mut seed = [0u8; 32];",
        "let mut secret = vec![0u8; 32];",
        "fn from_seed(seed: [u8; 32]) {}",
        "let digest = [0u8; 32];",
        r#"// let password = "some text";"#,
        r#"/* let password = "some text"; /* */ */"#,
        r#"let c = '"'; let password = read(); let d = '"';"#,
        r#"#[cfg(test)] mod tests { const SECRET: &str = "some text"; }"#,
        r#"#[test] fn t() { let secret = "some text"; }"#,
        r#"#[cfg(all(test, unix))] const SECRET: &str = "some text";"#,
        r#"error("the dev key is not set")"#,
    ] {
        assert_eq!(found(source), [""; 0], "{source}");
    }
}

#[test]
fn code_after_a_test_and_code_for_more_than_tests_is_read() {
    for source in [
        r#"#[cfg(test)] mod tests { fn f() {} } const SECRET: &str = "some text";"#,
        r#"#[cfg(test)] use a::{b, c}; const SECRET: &str = "some text";"#,
        r#"#[cfg(test)] mod tests; const SECRET: &str = "some text";"#,
        r#"#[cfg(not(test))] const SECRET: &str = "some text";"#,
        r#"#[cfg(any(test, feature = "x"))] const SECRET: &str = "some text";"#,
    ] {
        assert_eq!(found(source).len(), 1, "{source}");
    }
}

#[test]
fn the_last_word_of_a_name_counts() {
    for name in [
        "secret",
        "JWT_SECRET",
        "db_password",
        "api_key",
        "private_key",
        "seed",
    ] {
        assert!(holds_a_secret(name), "{name}");
    }
    for name in [
        "secret_name",
        "password_policy",
        "key",
        "public_key",
        "cache_key",
        "seeds",
    ] {
        assert!(!holds_a_secret(name), "{name}");
    }
}
