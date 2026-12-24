// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! key-auth plugin — a request needs the key of a consumer.
//!
//! Settings, those of Kong 3.9:
//!
//! * `key_names` (`["apikey", "x-api-key"]`): the headers or parameters the
//!   key may be in. Two different keys in one request are refused.
//! * `key_in_header` (`true`), `key_in_query` (`true`), `key_in_body`
//!   (`false`): where to look. In a body, a form and a JSON object are read.
//! * `hide_credentials` (`false`): the service does not get the key.
//! * `run_on_preflight` (`true`): `OPTIONS` requests need a key too.
//! * `anonymous`: the id or name of the consumer that a request without a good
//!   key goes on as.
//! * `realm`: for the `WWW-Authenticate` header.

use super::consumer::{self, Found, Refused};
use super::{GatewayPlugin, PluginCtx, PluginResult};
use crate::store::SharedStore;
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;

pub struct KeyAuthPlugin {
    store: SharedStore,
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Settings {
    key_names: Vec<String>,
    key_in_header: bool,
    key_in_query: bool,
    key_in_body: bool,
    hide_credentials: bool,
    run_on_preflight: bool,
    anonymous: Option<String>,
    realm: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            key_names: vec!["apikey".into(), "x-api-key".into()],
            key_in_header: true,
            key_in_query: true,
            key_in_body: false,
            hide_credentials: false,
            run_on_preflight: true,
            anonymous: None,
            realm: None,
        }
    }
}

impl Settings {
    fn read(config: &Value) -> Result<Self, String> {
        let settings: Self = consumer::read(config)?;
        if settings.key_names.is_empty() {
            return Err("key_names is empty".into());
        }
        for name in &settings.key_names {
            consumer::check_name("key_names", name)?;
        }
        if !(settings.key_in_header || settings.key_in_query || settings.key_in_body) {
            return Err("the key can be in none of header, query and body".into());
        }
        consumer::check_realm(settings.realm.as_deref())?;
        Ok(settings)
    }

    fn has(&self, name: &str) -> bool {
        self.key_names.iter().any(|one| one == name)
    }
}

/// Why `config` cannot be the settings of this plugin, if so.
pub fn check_config(config: &Value) -> Result<(), String> {
    Settings::read(config).map(|_| ())
}

/// A body that has names in it.
enum Fields {
    Form(Vec<(String, String)>),
    Json(Map<String, Value>),
}

fn fields_of(ctx: &PluginCtx) -> Option<Fields> {
    let kind = ctx.headers.get("content-type")?.split(';').next()?.trim();
    if kind.eq_ignore_ascii_case("application/x-www-form-urlencoded") {
        let pairs = url::form_urlencoded::parse(&ctx.body).into_owned();
        Some(Fields::Form(pairs.collect()))
    } else if kind.eq_ignore_ascii_case("application/json") {
        serde_json::from_slice(&ctx.body).ok().map(Fields::Json)
    } else {
        None
    }
}

/// Every key in the request, each once. With `hide_credentials` they are taken
/// out of it.
fn take_keys(ctx: &mut PluginCtx, settings: &Settings) -> BTreeSet<String> {
    let mut keys = BTreeSet::new();
    if settings.key_in_header {
        for name in &settings.key_names {
            // The names in `headers` are in lower case.
            let name = name.to_ascii_lowercase();
            keys.extend(ctx.headers.get(&name).cloned());
            if settings.hide_credentials {
                ctx.headers.remove(&name);
            }
        }
    }
    if settings.key_in_query {
        let pairs: Vec<_> = url::form_urlencoded::parse(ctx.query.as_bytes())
            .into_owned()
            .collect();
        let (own, rest): (Vec<_>, Vec<_>) =
            pairs.into_iter().partition(|(name, _)| settings.has(name));
        if settings.hide_credentials && !own.is_empty() {
            let mut query = url::form_urlencoded::Serializer::new(String::new());
            ctx.query = query.extend_pairs(rest).finish();
        }
        keys.extend(own.into_iter().map(|(_, key)| key));
    }
    if settings.key_in_body {
        let rest = match fields_of(ctx) {
            Some(Fields::Form(pairs)) => {
                let (own, rest): (Vec<_>, Vec<_>) =
                    pairs.into_iter().partition(|(name, _)| settings.has(name));
                let is_in = !own.is_empty();
                keys.extend(own.into_iter().map(|(_, key)| key));
                let mut form = url::form_urlencoded::Serializer::new(String::new());
                is_in.then(|| form.extend_pairs(rest).finish())
            }
            Some(Fields::Json(mut object)) => {
                let own: Vec<Value> = settings
                    .key_names
                    .iter()
                    .filter_map(|name| object.remove(name))
                    .collect();
                let is_in = !own.is_empty();
                keys.extend(own.iter().filter_map(Value::as_str).map(str::to_owned));
                is_in.then(|| Value::Object(object).to_string())
            }
            None => None,
        };
        if let Some(rest) = rest.filter(|_| settings.hide_credentials) {
            let length = rest.len().to_string();
            ctx.headers.insert("content-length".into(), length);
            ctx.body = rest.into();
        }
    }
    keys.remove("");
    keys
}

impl KeyAuthPlugin {
    /// A plugin that takes credentials and consumers from `store`.
    pub fn new(store: SharedStore) -> Self {
        Self { store }
    }

    fn check(&self, ctx: &mut PluginCtx, settings: &Settings) -> Result<Found, Refused> {
        let refuse = |reason, message| {
            let challenge = consumer::challenge("Key", settings.realm.as_deref());
            consumer::unauthorized(reason, &challenge, json!({"message": message}))
        };
        let mut keys = take_keys(ctx, settings).into_iter();
        let key = match (keys.next(), keys.next()) {
            (Some(key), None) => key,
            (None, _) => return Err(refuse("no key", "No API key found in request")),
            (Some(_), Some(_)) => return Err(refuse("more than one key", "Unauthorized")),
        };
        self.store
            .key_auth_credential(&key)
            .filter(|known| {
                // 0 is no end, as in Kong.
                !known
                    .ttl
                    .filter(|ttl| *ttl > 0)
                    .is_some_and(|ttl| consumer::has_ended(known.created_at, ttl))
            })
            .and_then(|known| {
                consumer::found(&self.store, &known.consumer_id, known.id.to_string())
            })
            .ok_or_else(|| refuse("no credential with this key", "Unauthorized"))
    }
}

#[async_trait]
impl GatewayPlugin for KeyAuthPlugin {
    fn name(&self) -> &'static str {
        "key-auth"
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
        if !settings.run_on_preflight && ctx.method.eq_ignore_ascii_case("OPTIONS") {
            return PluginResult::Continue;
        }
        if settings.anonymous.is_some() && is_known {
            return PluginResult::Continue;
        }
        let result = self.check(ctx, &settings);
        let anonymous = settings.anonymous.as_deref();
        consumer::conclude(&self.store, ctx, self.name(), anonymous, result)
    }
}
