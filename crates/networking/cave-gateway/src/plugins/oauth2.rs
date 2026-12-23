// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! oauth2 plugin — a request needs an access token that is in the store.
//!
//! The token is in `Authorization: Bearer …` or in the parameter
//! `access_token`. It has to be in the store, in its time, and from an
//! application (client id) that still belongs to its consumer.
//!
//! The settings are those of Kong 3.9. The ones that say who may pass:
//!
//! * `global_credentials` (`false`): tokens of the store are for no service in
//!   particular, so none of them is good here unless this is `true`.
//! * `auth_header_name` (`"authorization"`), `hide_credentials` (`false`),
//!   `anonymous`, `realm`.
//!
//! The others are about giving out tokens (`scopes`, `mandatory_scope`,
//! `token_expiration`, `enable_…`, `provision_key`, `refresh_token_ttl`,
//! `reuse_refresh_token`, `pkce`, `accept_http_if_already_terminated`). They
//! are read and have no effect: this gateway has no endpoint that gives out
//! tokens, and a request to `/oauth2/token` needs one like every other.

use super::consumer::{self, Found, Refused};
use super::{GatewayPlugin, PluginCtx, PluginResult};
use crate::store::SharedStore;
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub struct OAuth2Plugin {
    store: SharedStore,
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
#[allow(dead_code, reason = "read, so that a wrong one is refused")]
struct Settings {
    scopes: Option<Vec<String>>,
    mandatory_scope: bool,
    provision_key: Option<String>,
    token_expiration: f64,
    enable_authorization_code: bool,
    enable_implicit_grant: bool,
    enable_client_credentials: bool,
    enable_password_grant: bool,
    hide_credentials: bool,
    accept_http_if_already_terminated: bool,
    anonymous: Option<String>,
    global_credentials: bool,
    auth_header_name: String,
    refresh_token_ttl: f64,
    reuse_refresh_token: bool,
    pkce: Pkce,
    realm: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Pkce {
    None,
    Lax,
    Strict,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            scopes: None,
            mandatory_scope: false,
            provision_key: None,
            token_expiration: 7200.0,
            enable_authorization_code: false,
            enable_implicit_grant: false,
            enable_client_credentials: false,
            enable_password_grant: false,
            hide_credentials: false,
            accept_http_if_already_terminated: false,
            anonymous: None,
            global_credentials: false,
            auth_header_name: "authorization".into(),
            refresh_token_ttl: 1_209_600.0,
            reuse_refresh_token: false,
            pkce: Pkce::Lax,
            realm: None,
        }
    }
}

impl Settings {
    fn read(config: &Value) -> Result<Self, String> {
        let settings: Self = consumer::read(config)?;
        if settings.mandatory_scope && settings.scopes.is_none() {
            return Err("mandatory_scope needs scopes".into());
        }
        consumer::check_name("auth_header_name", &settings.auth_header_name)?;
        consumer::check_realm(settings.realm.as_deref())?;
        Ok(settings)
    }
}

/// Why `config` cannot be the settings of this plugin, if so.
pub fn check_config(config: &Value) -> Result<(), String> {
    Settings::read(config).map(|_| ())
}

/// Every token in the request, each once. With `hide_credentials` they are
/// taken out of it.
fn take_tokens(ctx: &mut PluginCtx, settings: &Settings) -> BTreeSet<String> {
    let mut tokens = BTreeSet::new();
    let name = settings.auth_header_name.to_ascii_lowercase();
    let header = ctx.headers.get(&name);
    let words = header.and_then(|value| value.trim().split_once(char::is_whitespace));
    if let Some((scheme, token)) = words {
        if scheme.eq_ignore_ascii_case("bearer") || scheme.eq_ignore_ascii_case("token") {
            tokens.insert(token.trim().to_owned());
        }
    }
    let pairs = url::form_urlencoded::parse(ctx.query.as_bytes()).into_owned();
    let (own, rest): (Vec<_>, Vec<_>) = pairs.partition(|(name, _)| name == "access_token");
    if settings.hide_credentials {
        ctx.headers.remove(&name);
        if !own.is_empty() {
            let mut query = url::form_urlencoded::Serializer::new(String::new());
            ctx.query = query.extend_pairs(rest).finish();
        }
    }
    tokens.extend(own.into_iter().map(|(_, token)| token));
    tokens.remove("");
    tokens
}

impl OAuth2Plugin {
    /// A plugin that takes tokens, credentials and consumers from `store`.
    pub fn new(store: SharedStore) -> Self {
        Self { store }
    }

    /// Whose token it is, and its scope.
    fn check(
        &self,
        ctx: &mut PluginCtx,
        settings: &Settings,
    ) -> Result<(Found, Option<String>), Refused> {
        let challenge = consumer::challenge("Bearer", settings.realm.as_deref());
        let invalid = |reason| {
            let description = "The access token is invalid or has expired";
            let body = json!({"error": "invalid_token", "error_description": description});
            let separator = if settings.realm.is_some() { "," } else { "" };
            let challenge = format!("{challenge}{separator} error=\"invalid_token\"");
            consumer::unauthorized(reason, &challenge, body)
        };
        let mut tokens = take_tokens(ctx, settings).into_iter();
        let token = match (tokens.next(), tokens.next()) {
            (Some(token), None) => token,
            (None, _) => {
                let description = "The access token is missing";
                let body = json!({"error": "invalid_request", "error_description": description});
                return Err(consumer::unauthorized("no token", &challenge, body));
            }
            (Some(_), Some(_)) => return Err(invalid("more than one token")),
        };
        let known = self.store.oauth2_tokens.get(&token);
        let known = known.map(|entry| entry.value().clone());
        let known = known.ok_or_else(|| invalid("no such token"))?;
        if !settings.global_credentials {
            return Err(invalid("the token is not for this service"));
        }
        // Zero is a token without an end.
        if known.expires_in > 0 && consumer::has_ended(known.created_at, known.expires_in) {
            return Err(invalid("the token has ended"));
        }
        let owner = self.store.owner_of_oauth2_client(&known.client_id);
        if owner != Some(known.consumer_id) {
            return Err(invalid("the application of the token is not there"));
        }
        let found = consumer::found(&self.store, &known.consumer_id, known.client_id);
        let found = found.ok_or_else(|| invalid("the token has no consumer"))?;
        Ok((found, known.scope))
    }
}

#[async_trait]
impl GatewayPlugin for OAuth2Plugin {
    fn name(&self) -> &'static str {
        "oauth2"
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
        let (result, scope) = match self.check(ctx, &settings) {
            Ok((found, scope)) => (Ok(found), scope),
            Err(refused) => (Err(refused), None),
        };
        let anonymous = settings.anonymous.as_deref();
        let result = consumer::conclude(&self.store, ctx, self.name(), anonymous, result);
        if let Some(scope) = scope {
            let name = consumer::AUTHENTICATED_SCOPE.to_owned();
            ctx.headers.insert(name, scope);
        }
        result
    }
}

/// A text for a new access token, for a caller that puts it in the store.
pub fn generate_access_token() -> String {
    use rand::Rng;
    use rand::distributions::Alphanumeric;
    rand::thread_rng()
        .sample_iter(&Alphanumeric)
        .take(64)
        .map(char::from)
        .collect()
}
