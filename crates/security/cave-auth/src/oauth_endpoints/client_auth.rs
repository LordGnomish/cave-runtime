// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Client authentication for the endpoints a client calls directly (RFC
//! 6749 section 2.3): `client_secret_basic` and `client_secret_post`.
//!
//! Not supported: `client_secret_jwt`, `private_key_jwt` and mutual TLS. A
//! confidential client without a secret cannot authenticate.

use axum::Json;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

use crate::checks::ct_eq;
use crate::keycloak::client::{ClientStore, KeycloakClient};

/// The client did not authenticate. The caller learns no more than that.
pub(crate) struct InvalidClient;

impl IntoResponse for InvalidClient {
    fn into_response(self) -> Response {
        (
            StatusCode::UNAUTHORIZED,
            // RFC 6749 section 5.2.
            [(header::WWW_AUTHENTICATE, "Basic realm=\"clients\"")],
            Json(serde_json::json!({"error": "invalid_client"})),
        )
            .into_response()
    }
}

/// The client that sent a request, from the header or the form.
///
/// A public client is identified by its ID only. A confidential one has to
/// send its secret, in one of the two ways.
pub(crate) async fn authenticate(
    clients: &ClientStore,
    realm: &str,
    headers: &HeaderMap,
    form_id: Option<&str>,
    form_secret: Option<&str>,
) -> Result<KeycloakClient, InvalidClient> {
    let candidates = match basic(headers)? {
        Some(_) if form_secret.is_some() => return Err(InvalidClient),
        Some(candidates) => candidates,
        None => {
            let id = form_id.ok_or(InvalidClient)?;
            vec![(id.to_owned(), form_secret.unwrap_or_default().to_owned())]
        }
    };
    for (id, secret) in candidates {
        if form_id.is_some_and(|form_id| form_id != id) {
            continue;
        }
        if let Ok(client) = with_secret(clients, realm, &id, &secret).await {
            return Ok(client);
        }
    }
    Err(InvalidClient)
}

/// The client `id`, if it is enabled, and a public one or one with this
/// secret.
pub(crate) async fn with_secret(
    clients: &ClientStore,
    realm: &str,
    id: &str,
    secret: &str,
) -> Result<KeycloakClient, InvalidClient> {
    clients
        .get_by_client_id(realm, id)
        .await
        .filter(|client| client.enabled && (client.public_client || has_secret(client, secret)))
        .ok_or(InvalidClient)
}

fn has_secret(client: &KeycloakClient, given: &str) -> bool {
    client
        .secret
        .as_deref()
        .is_some_and(|secret| !secret.is_empty() && ct_eq(secret.as_bytes(), given.as_bytes()))
}

/// ID and secret from the `Authorization` header, if there is one. RFC 6749
/// section 2.3.1 has both encoded like a form; many clients send them as
/// they are, so that reading comes second.
fn basic(headers: &HeaderMap) -> Result<Option<Vec<(String, String)>>, InvalidClient> {
    let Some(value) = headers.get(header::AUTHORIZATION) else {
        return Ok(None);
    };
    let credentials = value
        .to_str()
        .ok()
        .and_then(|value| value.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("Basic"))
        .and_then(|(_, encoded)| STANDARD.decode(encoded.trim()).ok())
        .and_then(|octets| String::from_utf8(octets).ok())
        .ok_or(InvalidClient)?;
    let (id, secret) = credentials.split_once(':').ok_or(InvalidClient)?;
    let as_sent = (id.to_owned(), secret.to_owned());
    let mut candidates = Vec::with_capacity(2);
    if let (Some(id), Some(secret)) = (form_decode(id), form_decode(secret)) {
        candidates.push((id, secret));
    }
    if candidates.first() != Some(&as_sent) {
        candidates.push(as_sent);
    }
    Ok(Some(candidates))
}

fn form_decode(text: &str) -> Option<String> {
    let spaces = text.replace('+', " ");
    urlencoding::decode(&spaces)
        .ok()
        .map(|decoded| decoded.into_owned())
}
