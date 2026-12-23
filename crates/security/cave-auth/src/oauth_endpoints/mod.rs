// SPDX-License-Identifier: AGPL-3.0-or-later
// Source: keycloak/keycloak@v22.0.0 services/.../protocol/oidc/endpoints/
//
//! OAuth 2.0 / OIDC endpoints — completes the cave-auth Keycloak port
//! beyond the `token`/`userinfo`/`introspect`/`logout` endpoints already
//! in `keycloak::token_endpoint`.
//!
//! ## Endpoints implemented in this module
//! | Path | RFC / OIDC spec | Module |
//! |------|-----------------|--------|
//! | `GET  /realms/{realm}/protocol/openid-connect/auth` | RFC 6749 §4.1, OIDC Core | [`authorize`] |
//! | `POST /realms/{realm}/protocol/openid-connect/auth` | OIDC Core form_post | [`authorize`] |
//! | `POST /realms/{realm}/protocol/openid-connect/auth/device` | RFC 8628 device authorization | [`device_code`] |
//! | `POST /realms/{realm}/protocol/openid-connect/ext/ciba/auth` | OpenID CIBA Core | [`ciba`] |
//! | `POST /realms/{realm}/protocol/openid-connect/revoke` | RFC 7009 | [`revoke`] |
//! | `POST /realms/{realm}/protocol/openid-connect/ext/par/request` | RFC 9126 PAR | [`par`] |
//!
//! All endpoints share the `OAuthEndpointsState` set of stores
//! (authorization code, PAR records, device codes, CIBA requests).
//! Existing realm/client/user stores are injected from `keycloak::*`.

pub mod authorize;
pub mod authz_request;
pub mod ciba;
pub(crate) mod client_auth;
pub mod device_code;
pub mod par;
pub mod pkce;
pub mod revoke;

#[cfg(test)]
pub mod tests;

use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;

use crate::keycloak::{
    client::ClientStore,
    realm::RealmStore,
    token_endpoint::{REFRESH_TOKEN_TTL, session_to_end},
    user::{KeycloakUser, UserStore},
};

// ─── Authorization code store ────────────────────────────────────────────────

/// Single authorization-code record minted by `/auth` and exchanged at `/token`.
#[derive(Debug, Clone)]
pub struct AuthorizationCode {
    pub code: String,
    pub realm: String,
    pub client_id: String,
    pub user_sub: String,
    pub redirect_uri: String,
    pub scope: String,
    pub state: Option<String>,
    pub nonce: Option<String>,
    pub code_challenge: Option<String>,
    pub code_challenge_method: Option<pkce::PkceMethod>,
    pub exp_unix: i64,
}

/// What a client sends to exchange a code, and the client and realm it was
/// sent for.
#[derive(Debug, Clone, Copy)]
pub struct CodeRedemption<'a> {
    pub code: &'a str,
    pub realm: &'a str,
    pub client_id: &'a str,
    pub redirect_uri: &'a str,
    pub code_verifier: Option<&'a str>,
}

#[derive(Clone, Default)]
pub struct AuthorizationCodeStore {
    inner: Arc<RwLock<HashMap<String, AuthorizationCode>>>,
}

impl AuthorizationCodeStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn put(&self, code: AuthorizationCode) {
        self.inner.write().await.insert(code.code.clone(), code);
    }

    /// Removes a code without any check. [`Self::redeem`] is what a token
    /// endpoint needs.
    pub async fn take(&self, code: &str) -> Option<AuthorizationCode> {
        self.inner.write().await.remove(code)
    }

    /// Redeems a code (RFC 6749 section 4.1.3, RFC 7636 section 4.6): it has
    /// to be issued in this realm to this client for this address, before
    /// its end, and the verifier has to belong to the challenge. A verifier
    /// for a code without a challenge is refused too: its challenge did not
    /// arrive.
    ///
    /// No endpoint of this crate exchanges codes yet; this is for the one that
    /// will.
    ///
    /// The code is used up in any case. The caller has authenticated the
    /// client. The error is the `error` of the token response.
    pub async fn redeem(
        &self,
        redemption: &CodeRedemption<'_>,
        now_unix: i64,
    ) -> Result<AuthorizationCode, &'static str> {
        const REFUSED: &str = "invalid_grant";
        let code = self.take(redemption.code).await.ok_or(REFUSED)?;
        if now_unix >= code.exp_unix
            || code.realm != redemption.realm
            || code.client_id != redemption.client_id
            || code.redirect_uri != redemption.redirect_uri
        {
            return Err(REFUSED);
        }
        match (
            &code.code_challenge,
            code.code_challenge_method,
            redemption.code_verifier,
        ) {
            (Some(challenge), Some(method), Some(verifier)) => {
                pkce::verify(verifier, challenge, method)?;
            }
            (None, None, None) => {}
            _ => return Err(REFUSED),
        }
        Ok(code)
    }

    pub async fn len(&self) -> usize {
        self.inner.read().await.len()
    }
}

// ─── Pushed Authorization Request store (RFC 9126) ───────────────────────────

#[derive(Debug, Clone)]
pub struct ParRecord {
    pub request_uri: String,
    pub client_id: String,
    pub realm: String,
    /// Stored serialised query string of the original authorize parameters.
    pub stored_request: String,
    pub exp_unix: i64,
}

#[derive(Clone, Default)]
pub struct ParStore {
    inner: Arc<RwLock<HashMap<String, ParRecord>>>,
}

impl ParStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn put(&self, rec: ParRecord) {
        self.inner
            .write()
            .await
            .insert(rec.request_uri.clone(), rec);
    }

    pub async fn take(&self, uri: &str) -> Option<ParRecord> {
        self.inner.write().await.remove(uri)
    }

    pub async fn len(&self) -> usize {
        self.inner.read().await.len()
    }
}

// ─── Device code store (RFC 8628) ────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct DeviceAuthorization {
    pub device_code: String,
    pub user_code: String,
    pub realm: String,
    pub client_id: String,
    pub scope: String,
    pub exp_unix: i64,
    /// Polling interval in seconds (RFC 8628 §3.2 default 5).
    pub interval: i64,
    /// `pending` | `approved` | `denied` | `expired`
    pub status: DeviceStatus,
    pub approved_user_sub: Option<String>,
    pub last_poll_unix: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceStatus {
    Pending,
    Approved,
    Denied,
    Expired,
}

/// Whether a request may be answered at `now`: `expired_token` after its end,
/// `slow_down` for a poll that comes before `interval` seconds are over.
fn check_poll(
    now: i64,
    exp_unix: i64,
    interval: i64,
    last_poll: &mut i64,
) -> Result<(), &'static str> {
    if now > exp_unix {
        return Err("expired_token");
    }
    let before = std::mem::replace(last_poll, now);
    if before > 0 && now - before < interval {
        return Err("slow_down");
    }
    Ok(())
}

#[derive(Default)]
struct Devices {
    by_device: HashMap<String, DeviceAuthorization>,
    /// From the user code to the device code.
    by_user: HashMap<String, String>,
}

impl Devices {
    fn take(&mut self, device_code: &str) -> Option<DeviceAuthorization> {
        let auth = self.by_device.remove(device_code)?;
        self.by_user.remove(&auth.user_code);
        Some(auth)
    }
}

/// The device authorizations. What decides something about one and changes it
/// for that, [`Self::poll`] and [`Self::approve`], is one step for everybody
/// else.
#[derive(Clone, Default)]
pub struct DeviceCodeStore {
    inner: Arc<RwLock<Devices>>,
}

impl DeviceCodeStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn put(&self, auth: DeviceAuthorization) {
        let mut devices = self.inner.write().await;
        devices
            .by_user
            .insert(auth.user_code.clone(), auth.device_code.clone());
        devices.by_device.insert(auth.device_code.clone(), auth);
    }

    pub async fn get_by_device(&self, device_code: &str) -> Option<DeviceAuthorization> {
        self.inner.read().await.by_device.get(device_code).cloned()
    }

    pub async fn get_by_user(&self, user_code: &str) -> Option<DeviceAuthorization> {
        let devices = self.inner.read().await;
        let device_code = devices.by_user.get(user_code)?;
        devices.by_device.get(device_code).cloned()
    }

    /// Removes an authorization, so that it is used once. `None` if another
    /// request was first.
    pub async fn take(&self, device_code: &str) -> Option<DeviceAuthorization> {
        self.inner.write().await.take(device_code)
    }

    /// Replaces an authorization that is there. One that was taken is not
    /// put back.
    pub async fn update(&self, auth: DeviceAuthorization) {
        if let Some(stored) = self
            .inner
            .write()
            .await
            .by_device
            .get_mut(&auth.device_code)
        {
            *stored = auth;
        }
    }

    /// The answer to a poll of `client_id` (RFC 8628 section 3.5): the
    /// authorization, which is taken with that, or the `error` of the token
    /// response.
    pub async fn poll(
        &self,
        realm: &str,
        client_id: &str,
        device_code: &str,
        now: i64,
    ) -> Result<DeviceAuthorization, &'static str> {
        let mut devices = self.inner.write().await;
        let auth = devices
            .by_device
            .get_mut(device_code)
            .filter(|auth| auth.realm == realm && auth.client_id == client_id)
            .ok_or("invalid_grant")?;
        check_poll(now, auth.exp_unix, auth.interval, &mut auth.last_poll_unix)?;
        match auth.status {
            DeviceStatus::Pending => Err("authorization_pending"),
            DeviceStatus::Denied => Err("access_denied"),
            DeviceStatus::Expired => Err("expired_token"),
            DeviceStatus::Approved => devices.take(device_code).ok_or("invalid_grant"),
        }
    }

    /// Notes that the user `sub` has approved the device. `false` if it does
    /// not wait for that any more.
    pub async fn approve(&self, device_code: &str, sub: &str, now: i64) -> bool {
        let mut devices = self.inner.write().await;
        let waiting = devices
            .by_device
            .get_mut(device_code)
            .filter(|auth| auth.status == DeviceStatus::Pending && now <= auth.exp_unix);
        let Some(auth) = waiting else {
            return false;
        };
        auth.status = DeviceStatus::Approved;
        auth.approved_user_sub = Some(sub.to_owned());
        true
    }

    pub async fn len(&self) -> usize {
        self.inner.read().await.by_device.len()
    }
}

// ─── CIBA store (OpenID Client-Initiated Backchannel Auth) ───────────────────

#[derive(Debug, Clone)]
pub struct CibaRequest {
    pub auth_req_id: String,
    pub realm: String,
    pub client_id: String,
    pub user_sub: String,
    pub scope: String,
    pub exp_unix: i64,
    pub interval: i64,
    pub status: CibaStatus,
    pub last_poll_unix: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CibaStatus {
    Pending,
    Approved,
    Denied,
    Expired,
}

/// The backchannel requests. As with [`DeviceCodeStore`], [`Self::poll`] and
/// [`Self::answer`] are one step each.
#[derive(Clone, Default)]
pub struct CibaStore {
    inner: Arc<RwLock<HashMap<String, CibaRequest>>>,
}

impl CibaStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn put(&self, r: CibaRequest) {
        self.inner.write().await.insert(r.auth_req_id.clone(), r);
    }

    pub async fn get(&self, id: &str) -> Option<CibaRequest> {
        self.inner.read().await.get(id).cloned()
    }

    /// Removes a request, so that it is used once. `None` if another call
    /// was first.
    pub async fn take(&self, id: &str) -> Option<CibaRequest> {
        self.inner.write().await.remove(id)
    }

    /// Replaces a request that is there. One that was taken is not put back.
    pub async fn update(&self, r: CibaRequest) {
        if let Some(stored) = self.inner.write().await.get_mut(&r.auth_req_id) {
            *stored = r;
        }
    }

    /// The answer to a poll of `client_id` (CIBA Core section 11): the
    /// request, which is taken with that, or the `error` of the token
    /// response.
    pub async fn poll(
        &self,
        realm: &str,
        client_id: &str,
        id: &str,
        now: i64,
    ) -> Result<CibaRequest, &'static str> {
        let mut requests = self.inner.write().await;
        let request = requests
            .get_mut(id)
            .filter(|request| request.realm == realm && request.client_id == client_id)
            .ok_or("invalid_grant")?;
        check_poll(
            now,
            request.exp_unix,
            request.interval,
            &mut request.last_poll_unix,
        )?;
        match request.status {
            CibaStatus::Pending => Err("authorization_pending"),
            CibaStatus::Denied => Err("access_denied"),
            CibaStatus::Expired => Err("expired_token"),
            CibaStatus::Approved => requests.remove(id).ok_or("invalid_grant"),
        }
    }

    /// Notes what the user has decided. `false` if the request does not wait
    /// for that any more.
    pub async fn answer(&self, id: &str, approved: bool, now: i64) -> bool {
        let mut requests = self.inner.write().await;
        let waiting = requests
            .get_mut(id)
            .filter(|request| request.status == CibaStatus::Pending && now <= request.exp_unix);
        let Some(request) = waiting else {
            return false;
        };
        request.status = if approved {
            CibaStatus::Approved
        } else {
            CibaStatus::Denied
        };
        true
    }

    pub async fn len(&self) -> usize {
        self.inner.read().await.len()
    }
}

// ─── Token revocation list (RFC 7009) ────────────────────────────────────────

/// The tokens that were given back. An entry stays for as long as a token of
/// this server can be good.
///
/// `keycloak::token_endpoint` asks it, if it is given the same store
/// ([`crate::keycloak::token_endpoint::KeycloakTokenService::with_revocations`]).
#[derive(Clone, Default)]
pub struct RevocationStore {
    inner: Arc<RwLock<Revoked>>,
}

/// Each by a hash, with the time from which on it does not matter.
#[derive(Default)]
struct Revoked {
    tokens: HashMap<[u8; 32], i64>,
    /// By the client that has given it back: a token, or a session with all
    /// its tokens.
    of_clients: HashMap<[u8; 32], i64>,
}

fn key(parts: &[&str]) -> [u8; 32] {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part);
    }
    hash.finalize().into()
}

impl RevocationStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Notes a token, whoever has given it back.
    pub async fn revoke(&self, token: &str) {
        self.note(token, &[]).await;
    }

    /// Notes a token that a client has given back, which has authenticated. It
    /// counts for this client: nobody ends a token of somebody else (RFC 7009
    /// section 2.1). With a refresh token goes the session.
    pub async fn revoke_for(&self, realm: &str, client_id: &str, token: &str) {
        let mut of_client = vec![key(&["token", realm, client_id, token])];
        if let Some(name) = session_to_end(realm, token) {
            of_client.push(key(&["session", realm, client_id, &name]));
        }
        self.note(token, &of_client).await;
    }

    async fn note(&self, token: &str, of_client: &[[u8; 32]]) {
        let now = chrono::Utc::now().timestamp();
        let until = now + REFRESH_TOKEN_TTL;
        let mut revoked = self.inner.write().await;
        revoked.tokens.retain(|_, until| *until > now);
        revoked.of_clients.retain(|_, until| *until > now);
        revoked.tokens.insert(key(&[token]), until);
        let entries = of_client.iter().map(|entry| (*entry, until));
        revoked.of_clients.extend(entries);
    }

    /// Whether anybody has given this token back.
    pub async fn is_revoked(&self, token: &str) -> bool {
        self.inner.read().await.tokens.contains_key(&key(&[token]))
    }

    /// Whether the client has given back this token of its own, or its session.
    pub(crate) async fn is_over(
        &self,
        realm: &str,
        client_id: &str,
        token: &str,
        session: &str,
    ) -> bool {
        let revoked = self.inner.read().await;
        [("token", token), ("session", session)]
            .iter()
            .any(|(kind, what)| {
                let entry = key(&[kind, realm, client_id, what]);
                revoked.of_clients.contains_key(&entry)
            })
    }

    pub async fn len(&self) -> usize {
        self.inner.read().await.tokens.len()
    }
}

// ─── Shared state ────────────────────────────────────────────────────────────

#[derive(Clone)]
pub struct OAuthEndpointsState {
    pub realms: RealmStore,
    pub clients: ClientStore,
    pub users: UserStore,
    pub codes: AuthorizationCodeStore,
    pub par: ParStore,
    pub devices: DeviceCodeStore,
    pub ciba: CibaStore,
    pub revocations: RevocationStore,
}

impl OAuthEndpointsState {
    pub fn new(realms: RealmStore, clients: ClientStore, users: UserStore) -> Self {
        Self {
            realms,
            clients,
            users,
            codes: AuthorizationCodeStore::new(),
            par: ParStore::new(),
            devices: DeviceCodeStore::new(),
            ciba: CibaStore::new(),
            revocations: RevocationStore::new(),
        }
    }
}

impl OAuthEndpointsState {
    /// Whether there is a realm of this name that is enabled.
    async fn has_realm(&self, realm: &str) -> bool {
        self.realms
            .get(realm)
            .await
            .is_some_and(|realm| realm.enabled)
    }

    /// The user with this name and password, if the account is enabled. The
    /// error is the answer.
    async fn sign_in(
        &self,
        realm: &str,
        username: &str,
        password: &str,
    ) -> Result<Option<KeycloakUser>, Response> {
        let user = self.users.sign_in(realm, username, password).await;
        user.map_err(|error| {
            tracing::warn!(%error, "a sign-in was not checked");
            come_again()
        })
    }
}

/// The answer when a password cannot be checked now.
pub(crate) fn come_again() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        [(header::RETRY_AFTER, "2")],
        Json(serde_json::json!({"error": "temporarily_unavailable"})),
    )
        .into_response()
}

/// Build the full OAuth-endpoints router.
pub fn oauth_endpoints_router(state: OAuthEndpointsState) -> Router {
    Router::new()
        .merge(authorize::router(state.clone()))
        .merge(device_code::router(state.clone()))
        .merge(ciba::router(state.clone()))
        .merge(revoke::router(state.clone()))
        .merge(par::router(state))
}
