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
pub mod id_token;
pub mod par;
pub mod pkce;
pub mod revoke;
pub mod users;

#[cfg(test)]
pub mod tests;

use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;
use uuid::Uuid;

use crate::somebody::Holder;
use users::Users;

use crate::keycloak::{
    client::ClientStore,
    realm::RealmStore,
    token_endpoint::{GivenBack, REFRESH_TOKEN_TTL, given_back},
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
    /// Whose it is, if the realm has [`Users`] of its own that say it.
    pub holder: Option<Holder>,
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

#[derive(Default)]
struct Codes {
    issued: HashMap<String, AuthorizationCode>,
    used: HashMap<String, Used>,
}

/// A code that somebody has redeemed.
struct Used {
    /// What it has begun, as soon as that is there.
    session: Option<Uuid>,
    again: bool,
    /// How long it is kept here.
    until: i64,
}

/// The address of the realm, as the clients know it. What is in front of the
/// endpoints puts it into the extensions of a request, if it is known.
#[derive(Debug, Clone)]
pub struct Issuer(pub String);

#[derive(Clone, Default)]
pub struct AuthorizationCodeStore {
    inner: Arc<RwLock<Codes>>,
}

impl AuthorizationCodeStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Keeps a code until it is redeemed. Those whose time is over go.
    pub async fn put(&self, code: AuthorizationCode) {
        let now = chrono::Utc::now().timestamp();
        let mut codes = self.inner.write().await;
        codes.issued.retain(|_, kept| kept.exp_unix > now);
        codes.issued.insert(code.code.clone(), code);
    }

    /// Notes which session a code has begun, for [`Self::begun_by`]. `false` if
    /// the code has come again since [`Self::redeem`]: then the session ends.
    pub async fn has_begun(&self, code: &str, session: Uuid) -> bool {
        let mut codes = self.inner.write().await;
        let Some(used) = codes.used.get_mut(code) else {
            // Its time here was over before the session was there.
            return false;
        };
        used.session = Some(session);
        !used.again
    }

    /// The session that a code has begun which comes once more. Somebody else
    /// can have it, so the session ends (RFC 6749 section 4.1.2).
    pub async fn begun_by(&self, code: &str) -> Option<Uuid> {
        let mut codes = self.inner.write().await;
        let used = codes.used.get_mut(code)?;
        used.again = true;
        used.session.take()
    }

    /// Removes a code without any check. [`Self::redeem`] is what a token
    /// endpoint needs.
    pub async fn take(&self, code: &str) -> Option<AuthorizationCode> {
        self.inner.write().await.issued.remove(code)
    }

    /// The same, and the code counts as used from here on.
    async fn use_up(&self, code: &str, now_unix: i64) -> Option<AuthorizationCode> {
        let mut codes = self.inner.write().await;
        let taken = codes.issued.remove(code)?;
        codes.used.retain(|_, used| used.until > now_unix);
        let used = Used {
            session: None,
            again: false,
            until: now_unix + USED_CODES,
        };
        codes.used.insert(code.into(), used);
        Some(taken)
    }

    /// Redeems a code (RFC 6749 section 4.1.3, RFC 7636 section 4.6): it has
    /// to be issued in this realm to this client for this address, before
    /// its end, and the verifier has to belong to the challenge. A verifier
    /// for a code without a challenge is refused too: its challenge did not
    /// arrive.
    ///
    /// The code is used up in any case. The caller has authenticated the
    /// client. The error is the `error` of the token response.
    pub async fn redeem(
        &self,
        redemption: &CodeRedemption<'_>,
        now_unix: i64,
    ) -> Result<AuthorizationCode, &'static str> {
        const REFUSED: &str = "invalid_grant";
        let code = self.use_up(redemption.code, now_unix).await;
        let code = code.ok_or(REFUSED)?;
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
        self.inner.read().await.issued.len()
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

/// The tokens that were given back. An entry stays for as long as the token or
/// its session can be good.
///
/// `keycloak::token_endpoint` asks it, if it is given the same store
/// ([`crate::keycloak::token_endpoint::KeycloakTokenService::with_revocations`]).
#[derive(Clone, Default)]
pub struct RevocationStore {
    inner: Arc<RwLock<Revoked>>,
}

/// By a hash of what is over, with the time from which on it does not matter.
#[derive(Default)]
struct Revoked {
    entries: HashMap<[u8; 32], i64>,
    /// When the entries were last looked through.
    tidied: i64,
}

/// How long a code that was used is remembered, in seconds.
const USED_CODES: i64 = 10 * 60;

/// How often the entries are looked through, in seconds.
const TIDY_EVERY: i64 = 60;

impl Revoked {
    /// Takes out what does not matter any more, once a minute. A token is good
    /// in the second of its end still.
    fn tidy(&mut self, now: i64) {
        // Both ways: a clock can be set back.
        if (now - self.tidied).abs() >= TIDY_EVERY {
            self.entries.retain(|_, until| *until >= now);
            self.tidied = now;
        }
    }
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

    /// Revokes a token for everybody: this is for the server itself.
    pub async fn revoke(&self, token: &str) {
        let until = chrono::Utc::now().timestamp() + REFRESH_TOKEN_TTL;
        self.note(key(&["any", token]), until).await;
    }

    /// Notes a token that a client has given back, which has authenticated. It
    /// counts if this server has given it to this client (RFC 7009 section
    /// 2.1); nothing is kept of any other text. With a refresh token goes the
    /// session.
    pub async fn revoke_for(&self, realm: &str, client_id: &str, token: &str) {
        match given_back(realm, client_id, token) {
            Some(GivenBack::Token { until }) => {
                let entry = key(&["token", realm, client_id, token]);
                self.note(entry, until).await;
            }
            Some(GivenBack::Session { name }) => {
                let until = chrono::Utc::now().timestamp() + REFRESH_TOKEN_TTL;
                let entry = key(&["session", realm, client_id, &name]);
                self.note(entry, until).await;
            }
            None => {}
        }
    }

    async fn note(&self, entry: [u8; 32], until: i64) {
        let now = chrono::Utc::now().timestamp();
        let mut revoked = self.inner.write().await;
        revoked.tidy(now);
        revoked.entries.insert(entry, until);
    }

    /// Whether the server has revoked this token.
    pub async fn is_revoked(&self, token: &str) -> bool {
        let revoked = self.inner.read().await;
        revoked.entries.contains_key(&key(&["any", token]))
    }

    /// Whether this token of the client is over: the server has revoked it, or
    /// the client has given it or its session back.
    pub(crate) async fn is_over(
        &self,
        realm: &str,
        client_id: &str,
        token: &str,
        session: &str,
    ) -> bool {
        let entries = [
            key(&["any", token]),
            key(&["token", realm, client_id, token]),
            key(&["session", realm, client_id, session]),
        ];
        let revoked = self.inner.read().await;
        entries
            .iter()
            .any(|entry| revoked.entries.contains_key(entry))
    }

    /// How many entries there are.
    pub async fn len(&self) -> usize {
        self.inner.read().await.entries.len()
    }

    pub async fn is_empty(&self) -> bool {
        self.len().await == 0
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
    /// Who signs in, in the place of `users`.
    pub(crate) others: Option<Arc<dyn Users>>,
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
            others: None,
        }
    }

    /// The people who sign in are those that `users` knows, and not the ones in
    /// the store of the users.
    pub fn with_users(mut self, users: Arc<dyn Users>) -> Self {
        self.others = Some(users);
        self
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
        user.map_err(|_| come_again())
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

#[cfg(test)]
mod given_back_tests {
    use super::RevocationStore;

    #[tokio::test]
    async fn what_was_given_back_goes_when_it_does_not_matter_any_more() {
        let store = RevocationStore::new();
        let now = chrono::Utc::now().timestamp();
        store.note([1; 32], now - 1).await;
        // A token is good in the second of its end still.
        store.note([4; 32], now + 3).await;
        // The entries are looked through once a minute.
        store.note([2; 32], now + 100).await;
        assert_eq!(store.len().await, 3);
        let mut revoked = store.inner.write().await;
        revoked.tidied = 0;
        revoked.tidy(now + 3);
        assert_eq!(revoked.entries.len(), 2);
        // Within the same minute nothing is looked through.
        revoked.tidy(now + 4);
        assert_eq!(revoked.entries.len(), 2);
        revoked.tidy(now + 3 + 60);
        assert_eq!(revoked.entries.len(), 1);
    }
}
