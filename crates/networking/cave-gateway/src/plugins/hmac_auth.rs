// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! hmac-auth plugin — a request needs a signature with the secret of a
//! consumer, in `Proxy-Authorization` or `Authorization`:
//!
//! ```text
//! Authorization: hmac username="…", algorithm="hmac-sha256",
//!                headers="date @request-target", signature="…"
//! ```
//!
//! The text that is signed has a line `name: value` for each name in
//! `headers`. `@request-target` stands for the method in lower case and the
//! path with its query, `request-line` for the first line of the request.
//!
//! Settings, those of Kong 3.9:
//!
//! * `clock_skew` (`300`): how many seconds `Date` or `X-Date` may be away.
//! * `algorithms` (`hmac-sha1`, `-sha256`, `-sha384`, `-sha512`).
//! * `enforce_headers` (`[]`): the names that have to be signed.
//! * `validate_request_body` (`false`): the header `Digest` is compared with
//!   the SHA-256 of the body.
//! * `hide_credentials` (`false`), `anonymous`, `realm`.
//!
//! Where it is stricter than Kong: the date that is near has to be one that is
//! signed, and so has the digest of a body. The answer to every refusal is the
//! same; the reason is in the log at the level `debug`.

use super::consumer::{self, Found, Refused};
use super::{GatewayPlugin, PluginCtx, PluginResult};
use crate::store::SharedStore;
use async_trait::async_trait;
use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::{DateTime, Utc};
use hmac::{Hmac, KeyInit, Mac};
use serde::Deserialize;
use serde_json::{Value, json};
use sha1::Sha1;
use sha2::{Digest, Sha256, Sha384, Sha512};
use std::collections::HashMap;

pub struct HmacAuthPlugin {
    store: SharedStore,
}

const ALGORITHMS: [&str; 4] = ["hmac-sha1", "hmac-sha256", "hmac-sha384", "hmac-sha512"];

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Settings {
    hide_credentials: bool,
    clock_skew: f64,
    anonymous: Option<String>,
    validate_request_body: bool,
    enforce_headers: Vec<String>,
    algorithms: Vec<String>,
    realm: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            hide_credentials: false,
            clock_skew: 300.0,
            anonymous: None,
            validate_request_body: false,
            enforce_headers: Vec::new(),
            algorithms: ALGORITHMS.map(str::to_owned).to_vec(),
            realm: None,
        }
    }
}

impl Settings {
    fn read(config: &Value) -> Result<Self, String> {
        let settings: Self = consumer::read(config)?;
        if settings.clock_skew <= 0.0 {
            return Err("clock_skew is more than 0".into());
        }
        if settings.algorithms.is_empty() {
            return Err("algorithms is empty".into());
        }
        for name in &settings.algorithms {
            if !ALGORITHMS.contains(&name.as_str()) {
                return Err(format!("algorithms: there is no `{name}`"));
            }
        }
        consumer::check_realm(settings.realm.as_deref())?;
        Ok(settings)
    }
}

/// Why `config` cannot be the settings of this plugin, if so.
pub fn check_config(config: &Value) -> Result<(), String> {
    Settings::read(config).map(|_| ())
}

type HmacSha1 = Hmac<Sha1>;
type HmacSha256 = Hmac<Sha256>;
type HmacSha384 = Hmac<Sha384>;
type HmacSha512 = Hmac<Sha512>;

/// The parameters after the word `hmac`. None are returned if one of them is
/// there twice or cannot be read.
fn parse_authorization_header(value: &str) -> HashMap<String, String> {
    let mut result = HashMap::new();
    let Some((scheme, rest)) = value.trim().split_once(char::is_whitespace) else {
        return result;
    };
    if !scheme.eq_ignore_ascii_case("hmac") {
        return result;
    }
    for part in rest.split(',') {
        let Some((name, value)) = part.split_once('=') else {
            return HashMap::new();
        };
        let name = name.trim().to_lowercase();
        let value = value.trim().trim_matches('"').to_string();
        if result.insert(name, value).is_some() {
            return HashMap::new();
        }
    }
    result
}

/// Whether `signature` is the HMAC of `text`. The comparison takes the same
/// time wherever the two differ.
fn is_hmac(algorithm: &str, secret: &[u8], text: &[u8], signature: &[u8]) -> bool {
    macro_rules! check {
        ($mac:ty) => {
            <$mac>::new_from_slice(secret).is_ok_and(|mut mac| {
                mac.update(text);
                mac.verify_slice(signature).is_ok()
            })
        };
    }
    match algorithm {
        "hmac-sha1" => check!(HmacSha1),
        "hmac-sha256" => check!(HmacSha256),
        "hmac-sha384" => check!(HmacSha384),
        "hmac-sha512" => check!(HmacSha512),
        _ => false,
    }
}

pub fn verify_hmac(
    signing_string: &str,
    signature_b64: &str,
    algorithm: &str,
    secret: &[u8],
) -> bool {
    STANDARD
        .decode(signature_b64)
        .is_ok_and(|given| is_hmac(algorithm, secret, signing_string.as_bytes(), &given))
}

/// The text that a client signs, with a request line of this HTTP version.
fn signing_string(ctx: &PluginCtx, names: &[&str], version: &str) -> String {
    let target = if ctx.query.is_empty() {
        ctx.path.clone()
    } else {
        format!("{}?{}", ctx.path, ctx.query)
    };
    let line = |name: &&str| match ctx.headers.get(&name.to_lowercase()) {
        Some(value) => format!("{name}: {value}"),
        None if *name == "@request-target" => {
            format!("{name}: {} {target}", ctx.method.to_lowercase())
        }
        None if *name == "request-line" => format!("{} {target} HTTP/{version}", ctx.method),
        None => format!("{name}:"),
    };
    names.iter().map(line).collect::<Vec<_>>().join("\n")
}

fn is_near(ctx: &PluginCtx, header: &str, skew: f64) -> bool {
    let date = ctx.headers.get(header);
    let date = date.and_then(|date| DateTime::parse_from_rfc2822(date.trim()).ok());
    date.is_some_and(|date| {
        let away = Utc::now().signed_duration_since(date).num_milliseconds();
        away.unsigned_abs() as f64 <= skew * 1000.0
    })
}

impl HmacAuthPlugin {
    /// A plugin that takes credentials and consumers from `store`.
    pub fn new(store: SharedStore) -> Self {
        Self { store }
    }

    /// The parameters of the first header that has a signature.
    fn parameters(ctx: &mut PluginCtx, settings: &Settings) -> HashMap<String, String> {
        for name in ["proxy-authorization", "authorization"] {
            let header = ctx.headers.get(name).map(String::as_str);
            let parameters = parse_authorization_header(header.unwrap_or_default());
            if !parameters.is_empty() {
                if settings.hide_credentials {
                    ctx.headers.remove(name);
                }
                return parameters;
            }
        }
        HashMap::new()
    }

    fn check(&self, ctx: &mut PluginCtx, settings: &Settings) -> Result<Found, &'static str> {
        let given = Self::parameters(ctx, settings);
        let parameter = |name: &str| given.get(name).map(String::as_str);
        let user = parameter("username").ok_or("no user name")?;
        let signature = parameter("signature").ok_or("no signature")?;
        let algorithm = parameter("algorithm").unwrap_or("hmac-sha256");
        if !settings.algorithms.iter().any(|one| one == algorithm) {
            return Err("an algorithm that is not in the settings");
        }
        let names: Vec<&str> = parameter("headers")
            .unwrap_or("date")
            .split_whitespace()
            .collect();
        let is_signed = |name: &str| names.iter().any(|one| one.eq_ignore_ascii_case(name));
        if !settings.enforce_headers.iter().all(|name| is_signed(name)) {
            return Err("a name of enforce_headers is not signed");
        }
        let has_time = |name| is_signed(name) && is_near(ctx, name, settings.clock_skew);
        if !has_time("x-date") && !has_time("date") {
            return Err("no signed date that is near");
        }

        let known = self.store.hmac_auth_credential(user);
        let known = known.ok_or("no credential for the user name")?;
        // The version is not known here. A text with another one than the
        // client has signed does not fit the signature.
        let is_good = ["1.1", "2.0", "1.0"].iter().any(|version| {
            let text = signing_string(ctx, &names, version);
            verify_hmac(&text, signature, algorithm, known.secret.as_bytes())
        });
        if !is_good || known.secret.is_empty() {
            return Err("another signature");
        }
        if settings.validate_request_body {
            let has_digest = match ctx.headers.get("digest") {
                None => ctx.body.is_empty(),
                Some(digest) => {
                    let body = STANDARD.encode(Sha256::digest(&ctx.body));
                    is_signed("digest") && *digest == format!("SHA-256={body}")
                }
            };
            if !has_digest {
                return Err("no signed digest of the body");
            }
        }
        consumer::found(&self.store, &known.consumer_id, known.username)
            .ok_or("the credential has no consumer")
    }
}

#[async_trait]
impl GatewayPlugin for HmacAuthPlugin {
    fn name(&self) -> &'static str {
        "hmac-auth"
    }

    async fn access(&self, ctx: &mut PluginCtx, config: &Value) -> PluginResult {
        let is_known = consumer::is_known(ctx);
        if !is_known {
            consumer::remove_consumer_headers(ctx);
        }
        let settings = match Settings::read(config) {
            Ok(settings) => settings,
            Err(reason) => return consumer::unreadable(ctx, self.name(), &reason),
        };
        if settings.anonymous.is_some() && is_known {
            return PluginResult::Continue;
        }
        let result = self
            .check(ctx, &settings)
            .map_err(|reason: &'static str| -> Refused {
                let challenge = consumer::challenge("hmac", settings.realm.as_deref());
                consumer::unauthorized(reason, &challenge, json!({"message": "Unauthorized"}))
            });
        let anonymous = settings.anonymous.as_deref();
        consumer::conclude(&self.store, ctx, self.name(), anonymous, result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_authorization_header() {
        let h = r#"hmac username="bob", algorithm="hmac-sha256", headers="date host", signature="abc==""#;
        let params = parse_authorization_header(h);
        assert_eq!(params.get("username").map(String::as_str), Some("bob"));
        assert_eq!(
            params.get("algorithm").map(String::as_str),
            Some("hmac-sha256")
        );
    }

    #[test]
    fn verify_sha256() {
        let secret = b"my-secret";
        let signing_string = "date: Mon, 01 Jan 2024 00:00:00 GMT";
        let mut hmac = HmacSha256::new_from_slice(secret).unwrap();
        hmac.update(signing_string.as_bytes());
        let b64 = STANDARD.encode(hmac.finalize().into_bytes());
        assert!(verify_hmac(signing_string, &b64, "hmac-sha256", secret));
        assert!(!verify_hmac(signing_string, &b64, "hmac-sha256", b"wrong"));
    }
}
