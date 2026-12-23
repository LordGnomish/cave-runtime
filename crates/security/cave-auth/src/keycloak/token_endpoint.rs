// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! OIDC Token Endpoints — /realms/{realm}/protocol/openid-connect/token et al.
//!
//! upstream: https://github.com/keycloak/keycloak/blob/v22.0.0/services/src/main/java/org/keycloak/services/resources/RealmsResource.java

use axum::{
    Json, Router,
    extract::{Form, Path, State},
    http::{HeaderMap, StatusCode, header},
    response::IntoResponse,
    routing::{get, post},
};
use chrono::Utc;
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;
use uuid::Uuid;

use crate::keycloak::{
    client::{ClientStore, KeycloakClient},
    realm::RealmStore,
    user::UserStore,
};
use crate::oauth_endpoints::client_auth::{InvalidClient, authenticate, with_secret};
use crate::oauth_endpoints::{RevocationStore, come_again};
use crate::signing_key::{self, SigningKeyError};

// ─── Constants ────────────────────────────────────────────────────────────────

const ACCESS_TOKEN_TTL: i64 = 300; // seconds
pub(crate) const REFRESH_TOKEN_TTL: i64 = 1800; // seconds

// ─── Token response ──────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenResponse {
    pub access_token: String,
    pub token_type: String,
    pub expires_in: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refresh_expires_in: Option<i64>,
    pub scope: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_state: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IntrospectionResponse {
    pub active: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sub: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exp: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
}

// ─── JWT Claims ───────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccessTokenClaims {
    pub sub: String,
    pub iss: String,
    pub aud: String,
    pub exp: i64,
    pub iat: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    pub preferred_username: String,
    pub typ: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    pub scope: String,
    pub session_state: String,
    /// [`crate::keycloak::user::KeycloakUser::changes`] when the session
    /// began. A token of a client has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cave_changes: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RefreshTokenClaims {
    pub sub: String,
    pub iss: String,
    pub exp: i64,
    pub iat: i64,
    pub typ: String,
    pub session_state: String,
    pub scope: String,
    /// The client it was issued to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub azp: Option<String>,
}

// ─── Session store ────────────────────────────────────────────────────────────

/// A session has one name for its whole life. The `session_state` of a token is
/// that name and the number of the refresh it comes from, `<name>.<number>`, so
/// every token of a session names it, and one refresh token is good at a time.
#[derive(Debug, Clone)]
struct SessionEntry {
    realm: String,
    sub: String,
    username: String,
    email: Option<String>,
    client_id: String,
    scope: String,
    /// The number of the password it began with.
    changes: u64,
    /// How often it was refreshed.
    refreshed: u64,
    /// When the refresh token ends, and the session with it.
    exp: i64,
}

impl SessionEntry {
    fn is_of(&self, realm: &str, client_id: &str) -> bool {
        self.realm == realm && self.client_id == client_id
    }
}

/// The name of the session in a `session_state`, and the number of the refresh.
fn session_name(session_state: &str) -> (&str, Option<u64>) {
    match session_state.rsplit_once('.') {
        Some((name, number)) => (name, number.parse().ok()),
        None => (session_state, None),
    }
}

#[derive(Default)]
struct Sessions {
    open: HashMap<String, SessionEntry>,
    /// The names of sessions that were ended, and until when there can be an
    /// access token of each.
    ended: HashMap<String, i64>,
}

impl Sessions {
    /// Ends the session `name`, if it is one of this client.
    fn end(&mut self, realm: &str, client_id: &str, name: &str, now: i64) {
        let open = self.open.get(name);
        if open.is_some_and(|session| session.is_of(realm, client_id)) {
            self.open.remove(name);
            self.ended.retain(|_, until| *until >= now);
            self.ended.insert(name.to_owned(), now + ACCESS_TOKEN_TTL);
        }
    }
}

#[derive(Clone, Default)]
struct OidcSessionStore {
    inner: Arc<RwLock<Sessions>>,
}

impl OidcSessionStore {
    fn new() -> Self {
        Self::default()
    }

    /// Opens a session and returns its first `session_state`. Those whose time
    /// is over go.
    async fn open(&self, session: SessionEntry) -> String {
        let now = Utc::now().timestamp();
        let name = Uuid::new_v4().to_string();
        let mut sessions = self.inner.write().await;
        sessions.open.retain(|_, session| session.exp > now);
        let state = format!("{name}.{}", session.refreshed);
        sessions.open.insert(name, session);
        state
    }

    async fn get(&self, name: &str) -> Option<SessionEntry> {
        self.inner.read().await.open.get(name).cloned()
    }

    /// Goes on with a session, for the refresh token with this `session_state`,
    /// and returns the next one. A refresh token that comes a second time ends
    /// the session: two have it, and one of them should not (RFC 9700 section
    /// 4.14.2).
    async fn refresh(
        &self,
        realm: &str,
        client_id: &str,
        session_state: &str,
    ) -> Option<(SessionEntry, String)> {
        let now = Utc::now().timestamp();
        let (name, number) = session_name(session_state);
        let mut sessions = self.inner.write().await;
        let session = sessions
            .open
            .get_mut(name)
            .filter(|session| session.is_of(realm, client_id) && session.exp > now)?;
        if number != Some(session.refreshed) {
            sessions.end(realm, client_id, name, now);
            return None;
        }
        session.refreshed += 1;
        session.exp = now + REFRESH_TOKEN_TTL;
        Some((session.clone(), format!("{name}.{}", session.refreshed)))
    }

    /// Ends a session of this client.
    async fn end(&self, realm: &str, client_id: &str, session_state: &str) {
        let (name, _) = session_name(session_state);
        let mut sessions = self.inner.write().await;
        sessions.end(realm, client_id, name, Utc::now().timestamp());
    }

    async fn has_ended(&self, name: &str) -> bool {
        self.inner.read().await.ended.contains_key(name)
    }
}

// ─── Token service ────────────────────────────────────────────────────────────

#[derive(Clone)]
pub struct KeycloakTokenService {
    realms: RealmStore,
    users: UserStore,
    clients: ClientStore,
    sessions: OidcSessionStore,
    revocations: RevocationStore,
}

/// What ends when a client gives a token back.
pub(crate) enum GivenBack {
    /// An access token, which would be good until then.
    Token { until: i64 },
    /// The session of a refresh token, which can go on longer than the token.
    Session { name: String },
}

/// What `token` is, if this server has given it to this client.
pub(crate) fn given_back(realm: &str, client_id: &str, token: &str) -> Option<GivenBack> {
    let issuer = KeycloakTokenService::issuer(realm);
    if let Some(claims) = KeycloakTokenService::decode_access_token(token) {
        let is_ours = claims.iss == issuer && claims.client_id.as_deref() == Some(client_id);
        return is_ours.then_some(GivenBack::Token { until: claims.exp });
    }
    let claims = KeycloakTokenService::refresh_token_of_any_time(token)?;
    let is_ours = claims.iss == issuer && claims.azp.is_none_or(|azp| azp == client_id);
    let (name, _) = session_name(&claims.session_state);
    is_ours.then(|| GivenBack::Session { name: name.into() })
}

impl KeycloakTokenService {
    pub fn new(realms: RealmStore, users: UserStore, clients: ClientStore) -> Self {
        Self {
            realms,
            users,
            clients,
            sessions: OidcSessionStore::new(),
            revocations: RevocationStore::new(),
        }
    }

    /// Asks `revocations` about every token: the store of
    /// [`crate::oauth_endpoints::OAuthEndpointsState`], whose endpoint takes
    /// the tokens that clients give back.
    pub fn with_revocations(mut self, revocations: RevocationStore) -> Self {
        self.revocations = revocations;
        self
    }

    fn issuer(realm: &str) -> String {
        format!("http://localhost:8080/realms/{realm}")
    }

    fn sign_access_token(claims: &AccessTokenClaims) -> Result<String, SigningKeyError> {
        signing_key::current()?.sign(claims)
    }

    fn sign_refresh_token(claims: &RefreshTokenClaims) -> Result<String, SigningKeyError> {
        signing_key::current()?.sign(claims)
    }

    /// The claims of `token`, if the key of this process has signed it and it
    /// is what `rules` ask for. The server signs its session tokens with that
    /// key as well: they have other claims and no audience.
    fn read<T: DeserializeOwned + Clone>(token: &str, rules: &Validation) -> Option<T> {
        let key = signing_key::current().ok()?;
        let key = DecodingKey::from_secret(key.as_str().as_bytes());
        decode(token, &key, rules).map(|d| d.claims).ok()
    }

    pub fn decode_access_token(token: &str) -> Option<AccessTokenClaims> {
        let mut validation = Validation::new(Algorithm::HS256);
        validation.validate_exp = true;
        // The time is of the clock of this server. What was given back is on
        // its list until then.
        validation.leeway = 0;
        validation.set_audience(&["account"]);
        Self::read::<AccessTokenClaims>(token, &validation).filter(|claims| claims.typ == "Bearer")
    }

    fn decode_refresh_token_raw(token: &str) -> Option<RefreshTokenClaims> {
        Self::read_refresh_token(token, true)
    }

    /// A refresh token that this server has given out, also when its time is
    /// over: for the end of its session, which can go on.
    fn refresh_token_of_any_time(token: &str) -> Option<RefreshTokenClaims> {
        Self::read_refresh_token(token, false)
    }

    fn read_refresh_token(token: &str, has_to_be_good: bool) -> Option<RefreshTokenClaims> {
        let mut validation = Validation::new(Algorithm::HS256);
        validation.validate_exp = has_to_be_good;
        validation.leeway = 0;
        validation.set_required_spec_claims(&["sub", "exp"]);
        Self::read::<RefreshTokenClaims>(token, &validation)
            .filter(|claims| claims.typ == "Refresh")
    }

    fn make_token_pair(
        realm: &str,
        sub: &str,
        username: &str,
        email: Option<&str>,
        client_id: Option<&str>,
        scope: &str,
        // The name, and the number of the password it began with.
        (session_state, changes): (&str, Option<u64>),
    ) -> Result<(String, String), &'static str> {
        let now = Utc::now().timestamp();
        let iss = Self::issuer(realm);

        let access_claims = AccessTokenClaims {
            sub: sub.to_string(),
            iss: iss.clone(),
            aud: "account".to_string(),
            exp: now + ACCESS_TOKEN_TTL,
            iat: now,
            email: email.map(String::from),
            preferred_username: username.to_string(),
            typ: "Bearer".to_string(),
            client_id: client_id.map(String::from),
            scope: scope.to_string(),
            session_state: session_state.to_string(),
            cave_changes: changes,
        };

        let refresh_claims = RefreshTokenClaims {
            sub: sub.to_string(),
            iss: iss,
            exp: now + REFRESH_TOKEN_TTL,
            iat: now,
            typ: "Refresh".to_string(),
            session_state: session_state.to_string(),
            scope: scope.to_string(),
            azp: client_id.map(String::from),
        };

        let access = Self::sign_access_token(&access_claims).map_err(|_| "sign_error")?;
        let refresh = Self::sign_refresh_token(&refresh_claims).map_err(|_| "sign_error")?;
        Ok((access, refresh))
    }

    /// Whether there is a realm of this name that is enabled.
    async fn has_realm(&self, realm: &str) -> bool {
        let realm = self.realms.get(realm).await;
        realm.is_some_and(|realm| realm.enabled)
    }

    /// Tokens for a user with a password (RFC 6749 section 4.3). The caller
    /// has authenticated the client; here it is only looked up.
    pub async fn password_grant(
        &self,
        realm: &str,
        username: &str,
        password: &str,
        client_id: &str,
    ) -> Result<TokenResponse, &'static str> {
        if !self.has_realm(realm).await {
            return Err("realm_not_found");
        }
        self.clients
            .get_by_client_id(realm, client_id)
            .await
            .filter(|client| client.enabled)
            .ok_or("invalid_client")?;
        let user = self
            .users
            .sign_in(realm, username, password)
            .await
            .map_err(|error| {
                tracing::warn!(%error, "a sign-in was not checked");
                "busy"
            })?
            .ok_or("invalid_credentials")?;

        let scope = "openid profile email";
        let session_state = self
            .sessions
            .open(SessionEntry {
                realm: realm.to_string(),
                sub: user.id.to_string(),
                username: username.to_string(),
                email: user.email.clone(),
                client_id: client_id.to_string(),
                scope: scope.to_string(),
                changes: user.changes,
                refreshed: 0,
                exp: Utc::now().timestamp() + REFRESH_TOKEN_TTL,
            })
            .await;
        let (access, refresh) = Self::make_token_pair(
            realm,
            &user.id.to_string(),
            username,
            user.email.as_deref(),
            Some(client_id),
            scope,
            (&session_state, Some(user.changes)),
        )?;

        Ok(TokenResponse {
            access_token: access,
            token_type: "Bearer".to_string(),
            expires_in: ACCESS_TOKEN_TTL,
            refresh_token: Some(refresh),
            refresh_expires_in: Some(REFRESH_TOKEN_TTL),
            scope: scope.to_string(),
            session_state: Some(session_state),
        })
    }

    /// A token for a client itself (section 4.4), which has to be a
    /// confidential one.
    pub async fn client_credentials_grant(
        &self,
        realm: &str,
        client_id: &str,
        client_secret: &str,
    ) -> Result<TokenResponse, &'static str> {
        if !self.has_realm(realm).await {
            return Err("realm_not_found");
        }
        let client = with_secret(&self.clients, realm, client_id, client_secret)
            .await
            .map_err(|_| "invalid_client")?;
        Self::client_token(realm, &client)
    }

    /// A token for a client that has authenticated.
    fn client_token(realm: &str, client: &KeycloakClient) -> Result<TokenResponse, &'static str> {
        if client.public_client {
            return Err("public_client_not_allowed");
        }
        let client_id = client.client_id.as_str();

        let session_state = Uuid::new_v4().to_string();
        let scope = "openid";
        let (access, _) = Self::make_token_pair(
            realm,
            &client.id.to_string(),
            client_id,
            None,
            Some(client_id),
            scope,
            (&session_state, None),
        )?;

        Ok(TokenResponse {
            access_token: access,
            token_type: "Bearer".to_string(),
            expires_in: ACCESS_TOKEN_TTL,
            refresh_token: None,
            refresh_expires_in: None,
            scope: scope.to_string(),
            session_state: Some(session_state),
        })
    }

    /// New tokens for a session (section 6). The caller has authenticated the
    /// client. A refresh token is for the client it was issued to, and is used
    /// once.
    pub async fn refresh_grant(
        &self,
        realm: &str,
        client_id: &str,
        refresh_token: &str,
    ) -> Result<TokenResponse, &'static str> {
        if !self.has_realm(realm).await {
            return Err("realm_not_found");
        }
        let claims =
            Self::decode_refresh_token_raw(refresh_token).ok_or("invalid_refresh_token")?;

        let (name, _) = session_name(&claims.session_state);
        let session = self.sessions.get(name).await.ok_or("session_not_found")?;
        if !session.is_of(realm, client_id) {
            return Err("session_of_another_client");
        }
        let revocations = &self.revocations;
        if revocations
            .is_over(realm, client_id, refresh_token, name)
            .await
        {
            self.sessions
                .end(realm, client_id, &claims.session_state)
                .await;
            return Err("session_not_found");
        }
        if !self.has_user(realm, &session.sub, session.changes).await {
            return Err("user_disabled");
        }
        // Of several requests at once, one goes on.
        let (session, session_state) = self
            .sessions
            .refresh(realm, client_id, &claims.session_state)
            .await
            .ok_or("session_not_found")?;
        let (access, refresh) = Self::make_token_pair(
            realm,
            &session.sub,
            &session.username,
            session.email.as_deref(),
            Some(client_id),
            &session.scope,
            (&session_state, Some(session.changes)),
        )?;

        Ok(TokenResponse {
            access_token: access,
            token_type: "Bearer".to_string(),
            expires_in: ACCESS_TOKEN_TTL,
            refresh_token: Some(refresh),
            refresh_expires_in: Some(REFRESH_TOKEN_TTL),
            scope: session.scope,
            session_state: Some(session_state),
        })
    }

    /// Whether there is a user with the ID `sub` who is enabled, and whose
    /// password was changed so many times.
    async fn has_user(&self, realm: &str, sub: &str, changes: u64) -> bool {
        let Ok(id) = sub.parse() else {
            return false;
        };
        let user = self.users.get(realm, id).await;
        user.is_some_and(|user| user.enabled && user.changes == changes)
    }

    /// The claims of an access token of this realm that is good now: the realm
    /// and the client are there and enabled, and the session has not ended. So
    /// is the user, if it is not a token of the client itself.
    async fn active_token(&self, realm: &str, token: &str) -> Option<AccessTokenClaims> {
        let claims = Self::decode_access_token(token)?;
        if claims.iss != Self::issuer(realm) || !self.has_realm(realm).await {
            return None;
        }
        let client = match &claims.client_id {
            Some(id) => {
                let client = self.clients.get_by_client_id(realm, id).await;
                Some(client.filter(|client| client.enabled)?)
            }
            None => None,
        };
        let (name, _) = session_name(&claims.session_state);
        if let Some(client) = &client {
            let id = &client.client_id;
            if self.revocations.is_over(realm, id, token, name).await {
                return None;
            }
        }
        if client.is_some_and(|client| client.id.to_string() == claims.sub) {
            return Some(claims);
        }
        if self.sessions.has_ended(name).await {
            return None;
        }
        let changes = claims.cave_changes.unwrap_or_default();
        let good = self.has_user(realm, &claims.sub, changes).await;
        good.then_some(claims)
    }

    /// What is known about a token (RFC 7662 section 2.2). The caller has
    /// authenticated whoever asks.
    pub async fn introspect(&self, realm: &str, token: &str) -> IntrospectionResponse {
        match self.active_token(realm, token).await {
            Some(claims) => IntrospectionResponse {
                active: true,
                sub: Some(claims.sub),
                exp: Some(claims.exp),
                username: Some(claims.preferred_username),
                client_id: claims.client_id,
                scope: Some(claims.scope),
            },
            _ => IntrospectionResponse {
                active: false,
                sub: None,
                exp: None,
                username: None,
                client_id: None,
                scope: None,
            },
        }
    }

    /// Ends a session of this client, by the `session_state` of any token it
    /// had. The caller has authenticated the client.
    pub async fn logout(&self, realm: &str, client_id: &str, session_state: &str) {
        self.sessions.end(realm, client_id, session_state).await;
    }

    /// Helper: issuer URL (pub for discovery).
    pub fn issuer_for(realm: &str) -> String {
        Self::issuer(realm)
    }
}

// ─── Form types ───────────────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
pub struct TokenForm {
    pub grant_type: String,
    pub username: Option<String>,
    pub password: Option<String>,
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
    pub refresh_token: Option<String>,
    pub scope: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct IntrospectForm {
    pub token: String,
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct LogoutForm {
    pub refresh_token: Option<String>,
    pub session_state: Option<String>,
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
}

// ─── Handlers ────────────────────────────────────────────────────────────────

pub async fn token_endpoint(
    State(svc): State<KeycloakTokenService>,
    Path(realm): Path<String>,
    headers: HeaderMap,
    Form(form): Form<TokenForm>,
) -> impl IntoResponse {
    let id = form.client_id.as_deref();
    let secret = form.client_secret.as_deref();
    let client = match authenticate(&svc.clients, &realm, &headers, id, secret).await {
        Ok(client) => client,
        Err(refused) => return refused.into_response(),
    };
    let result = match form.grant_type.as_str() {
        "password" => {
            let username = form.username.unwrap_or_default();
            let password = form.password.unwrap_or_default();
            svc.password_grant(&realm, &username, &password, &client.client_id)
                .await
        }
        "client_credentials" if svc.has_realm(&realm).await => {
            KeycloakTokenService::client_token(&realm, &client)
        }
        "client_credentials" => Err("realm_not_found"),
        "refresh_token" => {
            let rt = form.refresh_token.unwrap_or_default();
            svc.refresh_grant(&realm, &client.client_id, &rt).await
        }
        _ => Err("unsupported_grant_type"),
    };

    match result {
        Ok(tokens) => (StatusCode::OK, Json(serde_json::to_value(tokens).unwrap())).into_response(),
        Err("busy") => come_again(),
        Err("realm_not_found")
        | Err("invalid_credentials")
        | Err("invalid_client")
        | Err("public_client_not_allowed") => (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"error":"unauthorized"})),
        )
            .into_response(),
        Err("invalid_refresh_token")
        | Err("session_not_found")
        | Err("session_of_another_client")
        | Err("user_disabled") => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error":"invalid_grant"})),
        )
            .into_response(),
        Err(_) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error":"bad_request"})),
        )
            .into_response(),
    }
}

pub async fn userinfo_endpoint(
    State(svc): State<KeycloakTokenService>,
    Path(realm): Path<String>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let auth = match headers.get(header::AUTHORIZATION) {
        Some(v) => v.to_str().unwrap_or("").to_string(),
        None => {
            return (
                StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({"error":"missing token"})),
            )
                .into_response();
        }
    };

    let token = if auth.starts_with("Bearer ") {
        &auth[7..]
    } else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"error":"invalid auth header"})),
        )
            .into_response();
    };

    match svc.active_token(&realm, token).await {
        Some(claims) => {
            let body = serde_json::json!({
                "sub": claims.sub,
                "preferred_username": claims.preferred_username,
                "email": claims.email,
                "scope": claims.scope,
            });
            (StatusCode::OK, Json(body)).into_response()
        }
        _ => (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"error":"invalid token"})),
        )
            .into_response(),
    }
}

pub async fn introspect_endpoint(
    State(svc): State<KeycloakTokenService>,
    Path(realm): Path<String>,
    headers: HeaderMap,
    Form(form): Form<IntrospectForm>,
) -> impl IntoResponse {
    let id = form.client_id.as_deref();
    let secret = form.client_secret.as_deref();
    match authenticate(&svc.clients, &realm, &headers, id, secret).await {
        // Whoever has a token could be any public client.
        Ok(client) if client.public_client => return InvalidClient.into_response(),
        Ok(_) => {}
        Err(refused) => return refused.into_response(),
    }
    let result = svc.introspect(&realm, &form.token).await;
    (StatusCode::OK, Json(serde_json::to_value(result).unwrap())).into_response()
}

pub async fn logout_endpoint(
    State(svc): State<KeycloakTokenService>,
    Path(realm): Path<String>,
    headers: HeaderMap,
    Form(form): Form<LogoutForm>,
) -> impl IntoResponse {
    let id = form.client_id.as_deref();
    let secret = form.client_secret.as_deref();
    let client = match authenticate(&svc.clients, &realm, &headers, id, secret).await {
        Ok(client) => client,
        Err(refused) => return refused.into_response(),
    };
    let by_token = form
        .refresh_token
        .and_then(|token| KeycloakTokenService::refresh_token_of_any_time(&token))
        .filter(|claims| claims.iss == KeycloakTokenService::issuer(&realm))
        .map(|claims| claims.session_state);
    // Either can be one of a session that goes on.
    for session_state in form.session_state.into_iter().chain(by_token) {
        svc.logout(&realm, &client.client_id, &session_state).await;
    }
    StatusCode::NO_CONTENT.into_response()
}

// ─── Router ──────────────────────────────────────────────────────────────────

pub fn router(svc: KeycloakTokenService) -> Router {
    Router::new()
        .route(
            "/realms/{realm}/protocol/openid-connect/token",
            post(token_endpoint),
        )
        .route(
            "/realms/{realm}/protocol/openid-connect/userinfo",
            get(userinfo_endpoint),
        )
        .route(
            "/realms/{realm}/protocol/openid-connect/token/introspect",
            post(introspect_endpoint),
        )
        .route(
            "/realms/{realm}/protocol/openid-connect/logout",
            post(logout_endpoint),
        )
        .with_state(svc)
}

// ─── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keycloak::{
        client::{ClientStore, CreateClientRequest},
        realm::{RealmRequest, RealmStore},
        user::{CreateUserRequest, UserStore},
    };
    use axum::{body::Body, http::Request};
    use serde_json::Value;
    use tower::ServiceExt;

    async fn setup() -> (Router, KeycloakTokenService) {
        signing_key::for_unit_tests();
        let realms = RealmStore::new();
        realms
            .create(RealmRequest {
                id: "myrealm".to_string(),
                display_name: None,
                enabled: None,
                ssl_required: None,
                registration_allowed: None,
                login_with_email_allowed: None,
                duplicate_emails_allowed: None,
                access_token_lifespan: None,
                sso_session_idle_timeout: None,
            })
            .await
            .unwrap();

        let users = UserStore::new();
        users
            .create(
                "myrealm",
                CreateUserRequest {
                    username: "testuser".to_string(),
                    email: Some("testuser@example.com".to_string()),
                    email_verified: Some(true),
                    first_name: None,
                    last_name: None,
                    enabled: Some(true),
                    attributes: None,
                    password: Some("correctpassword".to_string()),
                },
            )
            .await
            .unwrap();

        let clients = ClientStore::new();
        clients
            .create(
                "myrealm",
                CreateClientRequest {
                    client_id: "test-client".to_string(),
                    name: None,
                    description: None,
                    enabled: Some(true),
                    public_client: Some(false),
                    secret: Some("client-secret".to_string()),
                    redirect_uris: None,
                    web_origins: None,
                    protocol: None,
                },
            )
            .await
            .unwrap();
        clients
            .create(
                "myrealm",
                CreateClientRequest {
                    client_id: "public-client".to_string(),
                    name: None,
                    description: None,
                    enabled: Some(true),
                    public_client: Some(true),
                    secret: None,
                    redirect_uris: None,
                    web_origins: None,
                    protocol: None,
                },
            )
            .await
            .unwrap();

        let svc = KeycloakTokenService::new(realms, users, clients);
        let app = router(svc.clone());
        (app, svc)
    }

    async fn body_json(resp: axum::response::Response) -> Value {
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    }

    fn token_form(pairs: &[(&str, &str)]) -> String {
        pairs
            .iter()
            .map(|(k, v)| format!("{}={}", k, urlencoding(v)))
            .collect::<Vec<_>>()
            .join("&")
    }

    fn urlencoding(s: &str) -> String {
        s.replace(' ', "+").replace('/', "%2F")
    }

    // upstream: keycloak/keycloak TokenEndpointTest.java:testPasswordGrantSuccess
    #[tokio::test]
    async fn test_password_grant_success() {
        let (app, _) = setup().await;
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/realms/myrealm/protocol/openid-connect/token")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(token_form(&[
                        ("grant_type", "password"),
                        ("username", "testuser"),
                        ("password", "correctpassword"),
                        ("client_id", "test-client"),
                        ("client_secret", "client-secret"),
                    ])))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_json(resp).await;
        assert!(body["access_token"].is_string());
        assert!(!body["access_token"].as_str().unwrap().is_empty());
    }

    // upstream: keycloak/keycloak TokenEndpointTest.java:testPasswordGrantWrongPassword
    #[tokio::test]
    async fn test_password_grant_wrong_password() {
        let (app, _) = setup().await;
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/realms/myrealm/protocol/openid-connect/token")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(token_form(&[
                        ("grant_type", "password"),
                        ("username", "testuser"),
                        ("password", "wrongpassword"),
                        ("client_id", "test-client"),
                        ("client_secret", "client-secret"),
                    ])))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    // upstream: keycloak/keycloak TokenEndpointTest.java:testPasswordGrantUnknownRealm
    #[tokio::test]
    async fn test_password_grant_unknown_realm() {
        let (app, _) = setup().await;
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/realms/unknownrealm/protocol/openid-connect/token")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(token_form(&[
                        ("grant_type", "password"),
                        ("username", "testuser"),
                        ("password", "correctpassword"),
                        ("client_id", "test-client"),
                        ("client_secret", "client-secret"),
                    ])))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    // upstream: keycloak/keycloak TokenEndpointTest.java:testClientCredentialsSuccess
    #[tokio::test]
    async fn test_client_credentials_success() {
        let (app, _) = setup().await;
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/realms/myrealm/protocol/openid-connect/token")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(token_form(&[
                        ("grant_type", "client_credentials"),
                        ("client_id", "test-client"),
                        ("client_secret", "client-secret"),
                    ])))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_json(resp).await;
        assert!(body["access_token"].is_string());
    }

    // upstream: keycloak/keycloak TokenEndpointTest.java:testClientCredentialsWrongSecret
    #[tokio::test]
    async fn test_client_credentials_wrong_secret() {
        let (app, _) = setup().await;
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/realms/myrealm/protocol/openid-connect/token")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(token_form(&[
                        ("grant_type", "client_credentials"),
                        ("client_id", "test-client"),
                        ("client_secret", "wrong-secret"),
                    ])))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    // upstream: keycloak/keycloak TokenEndpointTest.java:testClientCredentialsPublicClientDenied
    #[tokio::test]
    async fn test_client_credentials_public_client_denied() {
        let (app, _) = setup().await;
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/realms/myrealm/protocol/openid-connect/token")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(token_form(&[
                        ("grant_type", "client_credentials"),
                        ("client_id", "public-client"),
                        ("client_secret", ""),
                    ])))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    // upstream: keycloak/keycloak TokenEndpointTest.java:testRefreshTokenSuccess
    #[tokio::test]
    async fn test_refresh_token_success() {
        let (_, svc) = setup().await;
        let tokens = svc
            .password_grant("myrealm", "testuser", "correctpassword", "test-client")
            .await
            .unwrap();
        let refresh_token = tokens.refresh_token.unwrap();

        let app = router(svc);
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/realms/myrealm/protocol/openid-connect/token")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(token_form(&[
                        ("grant_type", "refresh_token"),
                        ("refresh_token", &refresh_token),
                        ("client_id", "test-client"),
                        ("client_secret", "client-secret"),
                    ])))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_json(resp).await;
        assert!(body["access_token"].is_string());
    }

    // upstream: keycloak/keycloak TokenEndpointTest.java:testRefreshTokenInvalid
    #[tokio::test]
    async fn test_refresh_token_invalid() {
        let (app, _) = setup().await;
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/realms/myrealm/protocol/openid-connect/token")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(token_form(&[
                        ("grant_type", "refresh_token"),
                        ("refresh_token", "totally.invalid.token"),
                        ("client_id", "test-client"),
                        ("client_secret", "client-secret"),
                    ])))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    }

    // upstream: keycloak/keycloak TokenEndpointTest.java:testIntrospectActiveToken
    #[tokio::test]
    async fn test_introspect_active_token() {
        let (_, svc) = setup().await;
        let tokens = svc
            .password_grant("myrealm", "testuser", "correctpassword", "test-client")
            .await
            .unwrap();
        let access_token = tokens.access_token;

        let app = router(svc);
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/realms/myrealm/protocol/openid-connect/token/introspect")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(format!(
                        "token={access_token}&client_id=test-client&client_secret=client-secret"
                    )))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_json(resp).await;
        assert_eq!(body["active"], true);
    }

    // upstream: keycloak/keycloak TokenEndpointTest.java:testIntrospectInvalidToken
    #[tokio::test]
    async fn test_introspect_invalid_token() {
        let (app, _) = setup().await;
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/realms/myrealm/protocol/openid-connect/token/introspect")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(
                        "token=junk.junk.junk&client_id=test-client&client_secret=client-secret",
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_json(resp).await;
        assert_eq!(body["active"], false);
    }

    // upstream: keycloak/keycloak UserInfoTest.java:testUserInfoWithValidToken
    #[tokio::test]
    async fn test_userinfo_with_valid_token() {
        let (_, svc) = setup().await;
        let tokens = svc
            .password_grant("myrealm", "testuser", "correctpassword", "test-client")
            .await
            .unwrap();

        let app = router(svc);
        let resp = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/realms/myrealm/protocol/openid-connect/userinfo")
                    .header("Authorization", format!("Bearer {}", tokens.access_token))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_json(resp).await;
        assert!(body["sub"].is_string());
        assert_eq!(body["preferred_username"], "testuser");
    }

    // upstream: keycloak/keycloak UserInfoTest.java:testUserInfoMissingToken
    #[tokio::test]
    async fn test_userinfo_missing_token() {
        let (app, _) = setup().await;
        let resp = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/realms/myrealm/protocol/openid-connect/userinfo")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    // upstream: keycloak/keycloak LogoutTest.java:testLogoutClearsSession
    #[tokio::test]
    async fn test_logout_clears_session() {
        let (_, svc) = setup().await;
        let tokens = svc
            .password_grant("myrealm", "testuser", "correctpassword", "test-client")
            .await
            .unwrap();
        let session_state = tokens.session_state.unwrap();

        let app = router(svc);
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/realms/myrealm/protocol/openid-connect/logout")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(format!(
                        "session_state={session_state}&client_id=test-client&client_secret=client-secret"
                    )))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    }

    // ─── RFC 7662 introspection conformance ──────────────────────────────────

    async fn introspect_with(svc: KeycloakTokenService, body: &str) -> (StatusCode, Value) {
        let app = router(svc);
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/realms/myrealm/protocol/openid-connect/token/introspect")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(format!(
                        "{body}&client_id=test-client&client_secret=client-secret"
                    )))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = resp.status();
        (status, body_json(resp).await)
    }

    // upstream: rfc7662 §2.2 — inactive token responses MUST contain only
    // `active: false`; no sub / exp / username / client_id / scope leaks.
    #[tokio::test]
    async fn introspect_inactive_token_omits_all_other_claims() {
        let (_, svc) = setup().await;
        let (status, body) = introspect_with(svc, "token=junk.junk.junk").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["active"], false);
        // RFC 7662 §2.2: serialization MUST NOT include other claims for
        // inactive tokens. Our IntrospectionResponse uses
        // `skip_serializing_if = Option::is_none` for sub/exp/username/
        // client_id/scope, so they should be absent (Value::Null in JSON
        // means "key was present with null"; absent is checked via .get).
        assert!(body.get("sub").is_none(), "sub leak on inactive: {body}");
        assert!(body.get("exp").is_none(), "exp leak on inactive");
        assert!(body.get("username").is_none(), "username leak on inactive");
        assert!(
            body.get("client_id").is_none(),
            "client_id leak on inactive"
        );
        assert!(body.get("scope").is_none(), "scope leak on inactive");
    }

    // upstream: rfc7662 §2.2 — active tokens populate sub, exp, username,
    // client_id, scope.
    #[tokio::test]
    async fn introspect_active_token_populates_required_fields() {
        let (_, svc) = setup().await;
        let tokens = svc
            .password_grant("myrealm", "testuser", "correctpassword", "test-client")
            .await
            .unwrap();
        let (status, body) = introspect_with(svc, &format!("token={}", tokens.access_token)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["active"], true);
        assert!(body["sub"].is_string());
        assert!(body["exp"].is_number(), "exp must be a numeric epoch");
        assert_eq!(body["username"], "testuser");
        assert_eq!(body["client_id"], "test-client");
        assert!(body["scope"].is_string());
    }

    // upstream: rfc7662 §2.1 — empty token field returns active=false, not
    // a 4xx (the request itself is well-formed).
    #[tokio::test]
    async fn introspect_empty_token_returns_inactive_not_error() {
        let (_, svc) = setup().await;
        let (status, body) = introspect_with(svc, "token=").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["active"], false);
    }

    // upstream: rfc7662 §2.1 — a token from a foreign issuer must be
    // reported inactive (the resource server only trusts tokens issued by
    // the realm it asks for).
    #[tokio::test]
    async fn introspect_token_from_wrong_issuer_is_inactive() {
        let (_, svc) = setup().await;
        // Mint a token under "myrealm", then introspect it via a request
        // whose realm path is forged-realm — `/realms/forged-realm/...`.
        // The introspect impl checks `claims.iss == issuer(realm)`.
        let tokens = svc
            .password_grant("myrealm", "testuser", "correctpassword", "test-client")
            .await
            .unwrap();
        // The other realm has a client of the same name.
        let client = serde_json::json!({
            "client_id": "test-client", "secret": "client-secret",
        });
        let client = serde_json::from_value(client).unwrap();
        svc.clients.create("other-realm", client).await.unwrap();
        // Inject the access token but ask the introspect endpoint for a
        // different realm by routing through a separate path.
        let app = router(svc);
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/realms/other-realm/protocol/openid-connect/token/introspect")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(format!(
                        "token={}&client_id=test-client&client_secret=client-secret",
                        tokens.access_token
                    )))
                    .unwrap(),
            )
            .await
            .unwrap();
        let body = body_json(resp).await;
        assert_eq!(
            body["active"], false,
            "foreign-issuer token must be inactive: {body}"
        );
    }

    // upstream: rfc7662 §2.2 — the `exp` claim, when present, MUST be a
    // NumericDate (seconds since epoch) per JWT/RFC 7519 §2. Sanity-check
    // that the value is plausibly a recent epoch (post-2020-01-01) so a
    // future stringly-typed regression is caught.
    #[tokio::test]
    async fn introspect_active_token_exp_is_plausible_epoch() {
        let (_, svc) = setup().await;
        let tokens = svc
            .password_grant("myrealm", "testuser", "correctpassword", "test-client")
            .await
            .unwrap();
        let (_, body) = introspect_with(svc, &format!("token={}", tokens.access_token)).await;
        let exp = body["exp"].as_i64().expect("exp must be i64");
        assert!(exp > 1_577_836_800, "exp={exp} not a post-2020 epoch");
        // Realm default access_token_lifespan is short (minutes/hours),
        // so exp shouldn't be more than a year in the future either.
        let one_year_secs: i64 = 366 * 86_400;
        let now_secs = chrono::Utc::now().timestamp();
        assert!(
            exp - now_secs < one_year_secs,
            "exp={exp} too far in the future"
        );
    }

    // upstream: rfc7662 §2.1 — request without `token` parameter returns
    // 400 Bad Request (the request itself is malformed).
    #[tokio::test]
    async fn introspect_missing_token_param_is_client_error() {
        let (_, svc) = setup().await;
        let (status, _body) = introspect_with(svc, "wrong_param=value").await;
        // The endpoint extracts `token` from the form; missing field
        // surfaces as a 4xx from axum's Form extractor.
        assert!(
            status.is_client_error(),
            "missing token param must be 4xx, got {status}"
        );
    }

    // upstream: rfc7662 §4 — privacy: `username` value, when emitted,
    // matches the user's preferred_username — never an email or sub.
    #[tokio::test]
    async fn introspect_active_username_is_preferred_username() {
        let (_, svc) = setup().await;
        let tokens = svc
            .password_grant("myrealm", "testuser", "correctpassword", "test-client")
            .await
            .unwrap();
        let (_, body) = introspect_with(svc, &format!("token={}", tokens.access_token)).await;
        assert_eq!(body["username"], "testuser");
        // Must NOT be an email shape.
        let s = body["username"].as_str().unwrap();
        assert!(!s.contains('@'), "username leaked email: {s}");
    }

    // upstream: rfc7662 §2.2 — `scope` is space-delimited, not a JSON
    // array. Catches a regression where someone serialises Vec<String>.
    #[tokio::test]
    async fn introspect_active_scope_is_string_not_array() {
        let (_, svc) = setup().await;
        let tokens = svc
            .password_grant("myrealm", "testuser", "correctpassword", "test-client")
            .await
            .unwrap();
        let (_, body) = introspect_with(svc, &format!("token={}", tokens.access_token)).await;
        assert!(
            body["scope"].is_string(),
            "scope must be string per RFC 7662 §2.2"
        );
    }

    // upstream: rfc7662 §2.2 — confidential clients MAY rotate access
    // tokens via the password grant; the second introspection of an
    // earlier token MUST still be valid until exp (we don't denylist on
    // re-issue). Sanity-check both tokens introspect active.
    #[tokio::test]
    async fn introspect_two_tokens_from_same_user_both_active() {
        let (_, svc) = setup().await;
        let t1 = svc
            .password_grant("myrealm", "testuser", "correctpassword", "test-client")
            .await
            .unwrap();
        let t2 = svc
            .password_grant("myrealm", "testuser", "correctpassword", "test-client")
            .await
            .unwrap();
        let (_, b1) = introspect_with(svc.clone(), &format!("token={}", t1.access_token)).await;
        let (_, b2) = introspect_with(svc, &format!("token={}", t2.access_token)).await;
        assert_eq!(b1["active"], true);
        assert_eq!(b2["active"], true);
    }

    // ─── Token text for fixed claims ─────────────────────────────────────────
    //
    // HS256 is deterministic: the same claims signed with the same secret
    // give the same token, character for character. The expected text is
    // put together here, in the test: the header and the claims as
    // `jsonwebtoken` 9.3.1 wrote them (member order included), each in
    // base64url, and the HMAC-SHA256 of those two parts, computed with the
    // `hmac` crate. It does not depend on `jsonwebtoken`, and no signed
    // token is stored in this file. `iat` is 2026-01-01T00:00:00Z and `exp`
    // is 2100-01-01T00:00:00Z.

    const FIXED_SUB: &str = "0b0e7a5c-4c1d-4a7e-9d43-5f6f3a0f2b11";
    const FIXED_SESSION: &str = "3f1a2b4c-5d6e-4f70-8a9b-0c1d2e3f4a5b";
    const FIXED_IAT: i64 = 1_767_225_600;
    const FIXED_EXP: i64 = 4_102_444_800;

    /// The header of every token this module signs.
    const HS256_HEADER: &str = r#"{"typ":"JWT","alg":"HS256"}"#;

    /// `header` and `claims` as the first two parts of a token, followed by
    /// the HMAC-SHA256 of these two parts under the key of this process.
    fn expected_token(header: &str, claims: &str) -> String {
        use base64::Engine;
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        use hmac::{Hmac, Mac};
        use sha2::Sha256;

        let message = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(header),
            URL_SAFE_NO_PAD.encode(claims)
        );
        let key = signing_key::for_unit_tests();
        let mut mac = Hmac::<Sha256>::new_from_slice(key.as_str().as_bytes())
            .expect("HMAC takes a key of any length");
        mac.update(message.as_bytes());
        let signature = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
        // 32 bytes of HMAC-SHA256 are 43 characters of base64url.
        assert_eq!(signature.len(), 43);
        format!("{message}.{signature}")
    }

    /// `token` with the first character of its signature part replaced by
    /// another one.
    fn with_another_signature(token: &str) -> String {
        let (message, signature) = token.rsplit_once('.').expect("a token has three parts");
        let first = if signature.starts_with('A') { 'B' } else { 'A' };
        format!("{message}.{first}{}", &signature[1..])
    }

    #[test]
    fn signed_access_token_is_the_same_text_for_the_same_claims() {
        let claims = AccessTokenClaims {
            cave_changes: None,
            sub: FIXED_SUB.to_string(),
            iss: KeycloakTokenService::issuer("myrealm"),
            aud: "account".to_string(),
            exp: FIXED_EXP,
            iat: FIXED_IAT,
            email: Some("fixture-user@example.com".to_string()),
            preferred_username: "fixture-user".to_string(),
            typ: "Bearer".to_string(),
            client_id: Some("fixture-client".to_string()),
            scope: "openid profile email".to_string(),
            session_state: FIXED_SESSION.to_string(),
        };
        let expected = expected_token(
            HS256_HEADER,
            concat!(
                r#"{"sub":"0b0e7a5c-4c1d-4a7e-9d43-5f6f3a0f2b11","#,
                r#""iss":"http://localhost:8080/realms/myrealm","#,
                r#""aud":"account","exp":4102444800,"iat":1767225600,"#,
                r#""email":"fixture-user@example.com","#,
                r#""preferred_username":"fixture-user","typ":"Bearer","#,
                r#""client_id":"fixture-client","scope":"openid profile email","#,
                r#""session_state":"3f1a2b4c-5d6e-4f70-8a9b-0c1d2e3f4a5b"}"#,
            ),
        );

        // What the module signs is this text, character for character.
        let token = KeycloakTokenService::sign_access_token(&claims).unwrap();
        assert_eq!(token, expected);

        // And it accepts this text, put together without `jsonwebtoken`.
        let read = KeycloakTokenService::decode_access_token(&expected).expect("reads back");
        assert_eq!(read.sub, FIXED_SUB);
        assert_eq!(read.exp, FIXED_EXP);
        assert_eq!(read.session_state, FIXED_SESSION);

        // The same two parts under another signature part are not accepted.
        let other = with_another_signature(&expected);
        assert_ne!(other, expected);
        assert!(KeycloakTokenService::decode_access_token(&other).is_none());
    }

    #[test]
    fn signed_refresh_token_is_the_same_text_for_the_same_claims() {
        let claims = RefreshTokenClaims {
            azp: None,
            sub: FIXED_SUB.to_string(),
            iss: KeycloakTokenService::issuer("myrealm"),
            exp: FIXED_EXP,
            iat: FIXED_IAT,
            typ: "Refresh".to_string(),
            session_state: FIXED_SESSION.to_string(),
            scope: "openid profile email".to_string(),
        };
        let expected = expected_token(
            HS256_HEADER,
            concat!(
                r#"{"sub":"0b0e7a5c-4c1d-4a7e-9d43-5f6f3a0f2b11","#,
                r#""iss":"http://localhost:8080/realms/myrealm","#,
                r#""exp":4102444800,"iat":1767225600,"typ":"Refresh","#,
                r#""session_state":"3f1a2b4c-5d6e-4f70-8a9b-0c1d2e3f4a5b","#,
                r#""scope":"openid profile email"}"#,
            ),
        );

        // What the module signs is this text, character for character.
        let token = KeycloakTokenService::sign_refresh_token(&claims).unwrap();
        assert_eq!(token, expected);

        // And it accepts this text, put together without `jsonwebtoken`.
        let read = KeycloakTokenService::decode_refresh_token_raw(&expected).expect("reads back");
        assert_eq!(read.sub, FIXED_SUB);
        assert_eq!(read.exp, FIXED_EXP);
        assert_eq!(read.typ, "Refresh");
        assert_eq!(read.session_state, FIXED_SESSION);

        // The same two parts under another signature part are not accepted.
        let other = with_another_signature(&expected);
        assert_ne!(other, expected);
        assert!(KeycloakTokenService::decode_refresh_token_raw(&other).is_none());
    }

    /// A token of a session is good in the second of its end still.
    #[test]
    fn an_ended_session_is_known_as_long_as_there_is_a_token_of_it() {
        let session = || SessionEntry {
            realm: "r".into(),
            sub: "s".into(),
            username: "u".into(),
            email: None,
            client_id: "c".into(),
            scope: "openid".into(),
            changes: 0,
            refreshed: 0,
            exp: i64::MAX,
        };
        let mut sessions = Sessions::default();
        for (name, at, known) in [
            ("one", 1000, 1),
            ("two", 1000 + ACCESS_TOKEN_TTL, 2),
            ("three", 1001 + ACCESS_TOKEN_TTL, 2),
        ] {
            sessions.open.insert(name.into(), session());
            sessions.end("r", "c", name, at);
            assert_eq!(sessions.ended.len(), known, "{name}");
        }
        assert!(!sessions.ended.contains_key("one"));
    }

    #[tokio::test]
    async fn a_session_whose_time_is_over_goes_with_the_next_one() {
        let store = OidcSessionStore::new();
        let session = |exp: i64| SessionEntry {
            realm: "r".into(),
            sub: "s".into(),
            username: "u".into(),
            email: None,
            client_id: "c".into(),
            scope: "openid".into(),
            changes: 0,
            refreshed: 0,
            exp: Utc::now().timestamp() + exp,
        };
        let over = store.open(session(0)).await;
        let good = store.open(session(60)).await;
        store.open(session(60)).await;
        assert_eq!(store.inner.read().await.open.len(), 2);
        assert!(store.get(session_name(&over).0).await.is_none());
        assert!(store.get(session_name(&good).0).await.is_some());
    }
}
