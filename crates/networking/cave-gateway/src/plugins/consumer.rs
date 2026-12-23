// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Who a request is from: what the plugins that find that out have in common.
//!
//! Each of them looks for its kind of credential in the request, compares it
//! with the store, and says here whose it is. With the setting `anonymous` a
//! request that shows no good one goes on as that consumer, and one that
//! another plugin has already found the consumer of is not asked again.

use super::{PluginCtx, PluginResult};
use crate::models::Consumer;
use crate::store::GatewayStore;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use uuid::Uuid;

/// What the service behind the gateway learns about the consumer. The gateway
/// alone sets these.
const CONSUMER_ID: &str = "x-consumer-id";
const CONSUMER_CUSTOM_ID: &str = "x-consumer-custom-id";
const CONSUMER_USERNAME: &str = "x-consumer-username";
const CREDENTIAL_IDENTIFIER: &str = "x-credential-identifier";
const ANONYMOUS_CONSUMER: &str = "x-anonymous-consumer";
pub(super) const CONSUMER_GROUPS: &str = "x-consumer-groups";
pub(super) const AUTHENTICATED_SCOPE: &str = "x-authenticated-scope";

/// Set in [`PluginCtx::ctx`] while the consumer is the one of `anonymous`.
const IS_ANONYMOUS: &str = "is_anonymous";

/// The consumer of a good credential.
pub(super) struct Found {
    pub consumer: Consumer,
    /// What the service may know the credential by. Not its secret.
    pub credential: String,
}

/// Why a request does not go on: for the log, and the answer to the client.
pub(super) struct Refused {
    pub reason: &'static str,
    pub answer: Response,
}

/// Whether this or another plugin knows who the request is from.
pub(super) fn is_known(ctx: &PluginCtx) -> bool {
    ctx.consumer_id.is_some() && !ctx.ctx.contains_key(IS_ANONYMOUS)
}

/// Takes away what the client says about the consumer, also where it is written
/// with underscores: CGI and what follows it do not tell the two apart.
pub(super) fn remove_consumer_headers(ctx: &mut PluginCtx) {
    let names = [
        CONSUMER_ID,
        CONSUMER_CUSTOM_ID,
        CONSUMER_USERNAME,
        CREDENTIAL_IDENTIFIER,
        ANONYMOUS_CONSUMER,
        CONSUMER_GROUPS,
        AUTHENTICATED_SCOPE,
        "x-authenticated-groups",
        "x-authenticated-userid",
    ];
    remove_headers(ctx, &names);
}

pub(super) fn remove_headers(ctx: &mut PluginCtx, names: &[&str]) {
    ctx.headers
        .retain(|name, _| !names.contains(&name.replace('_', "-").as_str()));
}

/// Makes `consumer` the one the request is from, for the plugins after this
/// one and for the service.
pub(super) fn set_consumer(
    store: &GatewayStore,
    ctx: &mut PluginCtx,
    consumer: &Consumer,
    credential: Option<&str>,
) {
    remove_consumer_headers(ctx);
    let mut set = |name: &str, value: Option<String>| {
        if let Some(value) = value {
            ctx.headers.insert(name.to_owned(), value);
        }
    };
    set(CONSUMER_ID, Some(consumer.id.to_string()));
    set(CONSUMER_CUSTOM_ID, consumer.custom_id.clone());
    set(CONSUMER_USERNAME, consumer.username.clone());
    set(CREDENTIAL_IDENTIFIER, credential.map(str::to_owned));
    let anonymous = credential.is_none().then(|| "true".to_owned());
    set(ANONYMOUS_CONSUMER, anonymous);
    ctx.ctx.remove(IS_ANONYMOUS);
    if credential.is_none() {
        ctx.ctx.insert(IS_ANONYMOUS.to_owned(), Value::Bool(true));
    }
    ctx.consumer_id = Some(consumer.id);
    ctx.consumer_username = consumer.username.clone();
    let groups = store.groups_of_consumer(&consumer.id);
    ctx.ctx.insert("consumer_groups".to_owned(), groups.into());
}

/// The consumer with this id, as the one of `credential`.
pub(super) fn found(store: &GatewayStore, id: &Uuid, credential: String) -> Option<Found> {
    let consumer = store.consumers.get(id)?.value().clone();
    Some(Found {
        consumer,
        credential,
    })
}

/// Lets the request go on as the consumer that was found, or as `anonymous`,
/// or not at all.
pub(super) fn conclude(
    store: &GatewayStore,
    ctx: &mut PluginCtx,
    plugin: &'static str,
    anonymous: Option<&str>,
    result: Result<Found, Refused>,
) -> PluginResult {
    let refused = match result {
        Ok(found) => {
            set_consumer(store, ctx, &found.consumer, Some(&found.credential));
            return PluginResult::Continue;
        }
        Err(refused) => refused,
    };
    if let Some(name) = anonymous {
        if let Some(consumer) = store.get_consumer_by_id_or_name(name) {
            set_consumer(store, ctx, &consumer, None);
            return PluginResult::Continue;
        }
        tracing::warn!(plugin, "there is no consumer `{name}`");
    }
    tracing::debug!(plugin, route = ?ctx.route_id, reason = refused.reason, "refused");
    PluginResult::Halt(refused.answer)
}

/// The settings of a plugin. What it does not know, or has another shape, is an
/// error: a rule that cannot be read is not one that is off.
pub(super) fn read<T: DeserializeOwned>(config: &Value) -> Result<T, String> {
    // A list would be taken for the fields in their order.
    if !config.is_object() {
        return Err("the settings are an object".into());
    }
    T::deserialize(config).map_err(|error| error.to_string())
}

/// The answer while the settings in the store cannot be read.
pub(super) fn unreadable(ctx: &PluginCtx, plugin: &'static str, reason: &str) -> PluginResult {
    tracing::error!(plugin, route = ?ctx.route_id, %reason, "settings");
    PluginResult::Halt(unexpected_error())
}

/// Says that the gateway cannot decide, and not why.
pub(super) fn unexpected_error() -> Response {
    let body = json!({"message": "An unexpected error occurred"});
    (StatusCode::INTERNAL_SERVER_ERROR, axum::Json(body)).into_response()
}

/// Whether `realm` can be written between quotes in a header.
pub(super) fn check_realm(realm: Option<&str>) -> Result<(), String> {
    let is_plain = |c: char| (c == ' ' || c.is_ascii_graphic()) && c != '"' && c != '\\';
    if realm.is_some_and(|realm| !realm.chars().all(is_plain)) {
        return Err("realm has a character that cannot be in the header".into());
    }
    Ok(())
}

/// Whether `name` can be the name of a header.
pub(super) fn check_name(setting: &str, name: &str) -> Result<(), String> {
    axum::http::HeaderName::from_bytes(name.as_bytes())
        .map(|_| ())
        .map_err(|_| format!("{setting}: `{name}` is not the name of a header"))
}

/// `Key`, or `Key realm="…"`.
pub(super) fn challenge(scheme: &str, realm: Option<&str>) -> String {
    match realm {
        Some(realm) => format!("{scheme} realm=\"{realm}\""),
        None => scheme.to_owned(),
    }
}

/// 401 with what the client is asked for.
pub(super) fn unauthorized(reason: &'static str, challenge: &str, body: Value) -> Refused {
    let challenge = HeaderValue::from_str(challenge).unwrap_or(HeaderValue::from_static("Unknown"));
    let headers = [(header::WWW_AUTHENTICATE, challenge)];
    let answer = (StatusCode::UNAUTHORIZED, headers, axum::Json(body)).into_response();
    Refused { reason, answer }
}

/// Whether something from `created_at` that is good for `seconds` has ended.
pub(super) fn has_ended(created_at: DateTime<Utc>, seconds: u64) -> bool {
    let age = (Utc::now() - created_at).num_seconds();
    u64::try_from(age).is_ok_and(|age| age >= seconds)
}
