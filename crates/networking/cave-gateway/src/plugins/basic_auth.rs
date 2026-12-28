// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! basic-auth plugin — a request needs the user name and password of a
//! consumer, in `Proxy-Authorization` or `Authorization`.
//!
//! Settings, those of Kong 3.9:
//!
//! * `hide_credentials` (`false`): the service does not get the header.
//! * `anonymous`: the id or name of the consumer that a request without a good
//!   password goes on as.
//! * `realm` (`"service"`): for the `WWW-Authenticate` header.

use super::consumer::{self, Found, Refused};
use super::{GatewayPlugin, PluginCtx, PluginResult};
use crate::store::SharedStore;
use async_trait::async_trait;
use base64::{Engine, engine::general_purpose::STANDARD};
use hmac::{Hmac, KeyInit, Mac};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::Sha256;

pub struct BasicAuthPlugin {
    store: SharedStore,
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Settings {
    hide_credentials: bool,
    anonymous: Option<String>,
    realm: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            hide_credentials: false,
            anonymous: None,
            realm: "service".into(),
        }
    }
}

impl Settings {
    fn read(config: &Value) -> Result<Self, String> {
        let settings: Self = consumer::read(config)?;
        consumer::check_realm(Some(&settings.realm))?;
        Ok(settings)
    }
}

/// Why `config` cannot be the settings of this plugin, if so.
pub fn check_config(config: &Value) -> Result<(), String> {
    Settings::read(config).map(|_| ())
}

fn salted(salt: &[u8], password: &str) -> Hmac<Sha256> {
    let mut mac = Hmac::<Sha256>::new_from_slice(salt).expect("HMAC takes a key of any length");
    mac.update(password.as_bytes());
    mac
}

/// What is stored of a password: a random salt and the HMAC-SHA256 with it.
pub fn hash(password: &str) -> String {
    let salt: [u8; 16] = rand::random();
    let digest = salted(&salt, password).finalize().into_bytes();
    format!("{}.{}", STANDARD.encode(salt), STANDARD.encode(digest))
}

/// Whether `stored` is what [`hash`] has made of this password.
pub fn is_password(stored: &str, password: &str) -> bool {
    let parts = stored.split_once('.').and_then(|(salt, digest)| {
        Some((STANDARD.decode(salt).ok()?, STANDARD.decode(digest).ok()?))
    });
    parts.is_some_and(|(salt, digest)| salted(&salt, password).verify_slice(&digest).is_ok())
}

/// The user name and password in a header.
fn read_header(header: &str) -> Option<(String, String)> {
    let (scheme, encoded) = header.trim().split_once(char::is_whitespace)?;
    if !scheme.eq_ignore_ascii_case("basic") {
        return None;
    }
    let decoded = String::from_utf8(STANDARD.decode(encoded.trim()).ok()?).ok()?;
    let (user, password) = decoded.split_once(':')?;
    Some((user.to_owned(), password.to_owned()))
}

impl BasicAuthPlugin {
    /// A plugin that takes credentials and consumers from `store`.
    pub fn new(store: SharedStore) -> Self {
        Self { store }
    }

    fn check(&self, ctx: &mut PluginCtx, settings: &Settings) -> Result<Found, Refused> {
        let mut found = None;
        for name in ["proxy-authorization", "authorization"] {
            let given = ctx.headers.get(name).and_then(|header| read_header(header));
            if settings.hide_credentials {
                ctx.headers.remove(name);
            }
            let Some((user, password)) = given else {
                continue;
            };
            let known = self.store.basic_auth_credential(&user);
            let known = known.filter(|known| is_password(&known.password, &password));
            found = found.or_else(|| {
                let known = known?;
                consumer::found(&self.store, &known.consumer_id, known.username)
            });
        }
        found.ok_or_else(|| {
            let challenge = consumer::challenge("Basic", Some(&settings.realm));
            let body = json!({"message": "Unauthorized"});
            consumer::unauthorized("no user with this password", &challenge, body)
        })
    }
}

#[async_trait]
impl GatewayPlugin for BasicAuthPlugin {
    fn name(&self) -> &'static str {
        "basic-auth"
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
        let result = self.check(ctx, &settings);
        let anonymous = settings.anonymous.as_deref();
        consumer::conclude(&self.store, ctx, self.name(), anonymous, result)
    }
}

#[cfg(test)]
mod tests {
    use super::{hash, is_password};

    /// What is stored has to be read by later versions as well; the value was
    /// computed with Python.
    #[test]
    fn a_stored_password_is_still_read() {
        let stored = "AAECAwQFBgcICQoLDA0ODw==.3Mw7EQWhNsWS76o8tg5OgFygx6jueGplwAKXBtsllFY=";
        assert!(is_password(stored, "example password"));
        assert!(!is_password(stored, "example passwore"));
        assert!(is_password(&hash("example password"), "example password"));
    }
}
