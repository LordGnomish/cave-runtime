// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Who may ask for a code or a token, and where it is sent: RFC 6749, RFC
//! 7636, RFC 8628, RFC 9126, CIBA Core, RFC 8693 and WS-Federation.

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use cave_auth::keycloak::client::{ClientStore, CreateClientRequest, UpdateClientRequest};
use cave_auth::keycloak::realm::{RealmRequest, RealmStore, RealmUpdateRequest};
use cave_auth::keycloak::user::{CreateUserRequest, UpdateUserRequest, UserStore};
use cave_auth::oauth_endpoints::pkce::{PkceMethod, compute_challenge};
use cave_auth::oauth_endpoints::{
    AuthorizationCode, AuthorizationCodeStore, CibaRequest, CibaStatus, CodeRedemption,
    DeviceAuthorization, DeviceStatus, Issuer, OAuthEndpointsState, ParRecord,
    oauth_endpoints_router,
};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

const BASE: &str = "/realms/r/protocol/openid-connect";
const CALLBACK: &str = "https://app.example.com/cb";

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

struct Setup {
    state: OAuthEndpointsState,
    alice: Uuid,
}

fn client(id: &str, public: bool, secret: Option<&str>) -> CreateClientRequest {
    CreateClientRequest {
        client_id: id.into(),
        name: None,
        description: None,
        enabled: Some(true),
        public_client: Some(public),
        secret: secret.map(str::to_owned),
        redirect_uris: Some(vec![CALLBACK.into(), format!("{CALLBACK}?tab=1")]),
        web_origins: None,
        protocol: None,
    }
}

impl Setup {
    async fn new() -> Self {
        let realms = RealmStore::new();
        for id in ["r", "other"] {
            let realm: RealmRequest = serde_json::from_value(json!({"id": id})).expect("a realm");
            realms.create(realm).await.expect("a realm");
        }
        let clients = ClientStore::new();
        for request in [
            client("public", true, None),
            client("confidential", false, Some("s+cr%t")),
            client("no-secret", false, None),
        ] {
            clients.create("r", request).await.expect("a client");
        }
        let users = UserStore::new();
        let mut alice = None;
        for name in ["alice", "bob"] {
            let user: CreateUserRequest =
                serde_json::from_value(json!({"username": name, "password": "pw"}))
                    .expect("a user");
            let user = users.create("r", user).await.expect("a user");
            alice.get_or_insert(user.id);
        }
        Self {
            state: OAuthEndpointsState::new(realms, clients, users),
            alice: alice.expect("two users"),
        }
    }

    fn app(&self) -> Router {
        oauth_endpoints_router(self.state.clone())
    }

    async fn send(&self, request: Request<Body>) -> (StatusCode, String, Value) {
        let response = self.app().oneshot(request).await.expect("an answer");
        let status = response.status();
        let location = response
            .headers()
            .get(header::LOCATION)
            .map(|value| value.to_str().expect("text").to_owned())
            .unwrap_or_default();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("the body");
        let body = serde_json::from_slice(&body).unwrap_or(Value::Null);
        (status, location, body)
    }

    async fn post(&self, path: &str, form: &[(&str, &str)]) -> (StatusCode, String, Value) {
        self.send(post(path, form).body(encode(form)).expect("a request"))
            .await
    }

    async fn get(&self, query: &[(&str, &str)]) -> (StatusCode, String, Value) {
        let query = serde_urlencoded::to_string(query).expect("a query");
        self.send(
            Request::builder()
                .uri(format!("{BASE}/auth?{query}"))
                .body(Body::empty())
                .expect("a request"),
        )
        .await
    }

    async fn disable_client(&self, client_id: &str) {
        self.update_client(client_id, json!({"enabled": false}))
            .await;
    }

    async fn update_client(&self, client_id: &str, update: Value) {
        let clients = &self.state.clients;
        let client = clients.get_by_client_id("r", client_id).await;
        let update: UpdateClientRequest = serde_json::from_value(update).expect("an update");
        clients
            .update("r", client.expect("a client").id, update)
            .await
            .expect("updated");
    }

    async fn disable_alice(&self) {
        let update: UpdateUserRequest =
            serde_json::from_value(json!({"enabled": false})).expect("an update");
        self.state
            .users
            .update("r", self.alice, update)
            .await
            .expect("updated");
    }
}

fn encode(form: &[(&str, &str)]) -> Body {
    Body::from(serde_urlencoded::to_string(form).expect("a form"))
}

fn post(path: &str, _: &[(&str, &str)]) -> axum::http::request::Builder {
    Request::builder()
        .method("POST")
        .uri(format!("{BASE}{path}"))
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
}

/// `form` with `value` for `name`, or without `name` if there is no value.
fn with<'a>(
    form: &[(&'a str, &'a str)],
    name: &'a str,
    value: Option<&'a str>,
) -> Vec<(&'a str, &'a str)> {
    let mut form: Vec<_> = form.iter().copied().filter(|(n, _)| *n != name).collect();
    form.extend(value.map(|value| (name, value)));
    form
}

const LOGIN: [(&str, &str); 9] = [
    ("client_id", "public"),
    ("redirect_uri", CALLBACK),
    ("response_type", "code"),
    ("scope", "openid"),
    ("state", "xyz"),
    (
        "code_challenge",
        "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM",
    ),
    ("code_challenge_method", "S256"),
    ("username", "alice"),
    ("password", "pw"),
];

// ── Authorization endpoint ───────────────────────────────────────────────────

#[tokio::test]
async fn a_code_goes_to_a_registered_address_of_a_known_client() {
    let setup = Setup::new().await;
    let (status, location, _) = setup.post("/auth", &LOGIN).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(
        location.starts_with(&format!("{CALLBACK}?code=")),
        "{location}"
    );

    for (name, value) in [
        ("redirect_uri", "https://example.org/cb"),
        ("redirect_uri", "https://app.example.com/cb/"),
        ("client_id", "nobody"),
    ] {
        let form = with(&LOGIN, name, Some(value));
        let (status, location, _) = setup.post("/auth", &form).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
        assert_eq!(location, "");
    }
    assert_eq!(setup.state.codes.len().await, 1);
}

#[tokio::test]
async fn an_address_with_a_query_keeps_it() {
    let setup = Setup::new().await;
    let address = format!("{CALLBACK}?tab=1");
    let form = with(&LOGIN, "redirect_uri", Some(&address));
    let (_, location, _) = setup.post("/auth", &form).await;
    assert!(
        location.starts_with(&format!("{address}&code=")),
        "{location}"
    );
}

#[tokio::test]
async fn an_error_goes_to_a_registered_address_only() {
    let setup = Setup::new().await;
    let query = with(&LOGIN[..7], "prompt", Some("none"));
    let (status, location, _) = setup.get(&query).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(location.contains("error=login_required"));

    let elsewhere = with(&query, "redirect_uri", Some("https://example.org/cb"));
    let unknown_client = with(&query, "client_id", Some("nobody"));
    let unknown_uri = with(
        &elsewhere,
        "request_uri",
        Some("urn:ietf:params:oauth:request_uri:unknown"),
    );
    for query in [elsewhere, unknown_client, unknown_uri] {
        let (status, location, _) = setup.get(&query).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query:?}");
        assert_eq!(location, "");
    }
}

#[tokio::test]
async fn a_response_type_without_a_code_is_not_supported() {
    let setup = Setup::new().await;
    for response_type in ["token", "id_token", "code id_token", "none"] {
        let form = with(&LOGIN, "response_type", Some(response_type));
        let form = with(&form, "nonce", Some("n"));
        let (_, location, _) = setup.post("/auth", &form).await;
        assert!(
            location.contains("error=unsupported_response_type"),
            "{response_type}: {location}"
        );
    }
    assert_eq!(setup.state.codes.len().await, 0);
}

#[tokio::test]
async fn a_challenge_is_in_the_characters_of_rfc_7636() {
    let setup = Setup::new().await;
    let good = "a".repeat(43);
    let bad = format!("{} ", "a".repeat(42));
    for (challenge, answer) in [(&good, "code="), (&bad, "error=invalid_request&")] {
        let form = with(&LOGIN, "code_challenge", Some(challenge));
        let (status, location, _) = setup.post("/auth", &form).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{challenge}");
        assert!(
            location.starts_with(&format!("{CALLBACK}?{answer}")),
            "{location}"
        );
    }
}

#[tokio::test]
async fn an_error_in_the_parameters_goes_back_to_the_client() {
    // RFC 6749 section 4.1.2.1.
    let setup = Setup::new().await;
    for (name, value, error) in [
        ("response_type", None, "invalid_request"),
        ("response_type", Some("other"), "unsupported_response_type"),
        ("prompt", Some("other"), "invalid_request"),
        ("code_challenge_method", Some("other"), "invalid_request"),
        // The names of the methods are as they are written.
        ("code_challenge_method", Some("s256"), "invalid_request"),
        // The answer is in the query; in no other place yet.
        ("response_mode", Some("form_post"), "invalid_request"),
        ("response_mode", Some("other"), "invalid_request"),
        (
            "response_type",
            Some("none code"),
            "unsupported_response_type",
        ),
    ] {
        let request = with(&LOGIN, name, value);
        for (status, location, _) in [
            setup.get(&request).await,
            setup.post("/auth", &request).await,
        ] {
            assert_eq!(status, StatusCode::SEE_OTHER, "{name}");
            let start = format!("{CALLBACK}?error={error}&");
            assert!(location.starts_with(&start), "{name}: {location}");
            assert!(location.ends_with("&state=xyz"), "{name}: {location}");
        }
    }
    assert_eq!(setup.state.codes.len().await, 0);
}

/// RFC 9207: the answer says from which realm it is, if the server knows where
/// it is. No cache keeps an answer with a code.
#[tokio::test]
async fn an_answer_to_the_client_says_from_whom_it_is() {
    let setup = Setup::new().await;
    let app = setup
        .app()
        .layer(axum::Extension(Issuer("https://id.example.com".into())));
    let wrong = with(&LOGIN, "prompt", Some("none"));
    for (form, part) in [(&LOGIN[..], "?code="), (&wrong[..], "?error=")] {
        let request = post("/auth", form).body(encode(form)).expect("a request");
        let answer = app.clone().oneshot(request).await.expect("an answer");
        let text = |name| answer.headers()[name].to_str().expect("text");
        let location = text(header::LOCATION);
        assert!(location.contains(part), "{location}");
        let end = "&state=xyz&iss=https%3A%2F%2Fid.example.com";
        assert!(location.ends_with(end), "{location}");
        assert_eq!(text(header::CACHE_CONTROL), "no-store");
    }
}

/// Two of a name, and a client could read the wrong one. Nor has it a fragment
/// (RFC 6749, section 3.1.2).
#[tokio::test]
async fn an_address_has_no_parameter_that_the_answer_has() {
    let setup = Setup::new().await;
    for query in ["code=1", "tab=1&STATE=1", "is%73=1", "error=1", "tab=1#a"] {
        let address = format!("{CALLBACK}?{query}");
        setup
            .update_client("public", json!({"redirect_uris": [address, CALLBACK]}))
            .await;
        let form = with(&LOGIN, "redirect_uri", Some(&address));
        let (status, _, _) = setup.post("/auth", &form).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}");
    }
    let (status, _, _) = setup.post("/auth", &LOGIN).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
}

#[tokio::test]
async fn a_public_client_sends_a_challenge() {
    // RFC 9700 section 2.1.1.
    let setup = Setup::new().await;
    let plain = with(&LOGIN, "code_challenge", None);
    let plain = with(&plain, "code_challenge_method", None);
    for (_, location, _) in [setup.get(&plain).await, setup.post("/auth", &plain).await] {
        assert!(location.contains("error=invalid_request"), "{location}");
    }
    let push = setup.post("/ext/par/request", &plain).await;
    assert_eq!(push.0, StatusCode::BAD_REQUEST);
    assert_eq!(push.2["error"], "invalid_request");

    // One with a secret may do without.
    let confidential = with(&plain, "client_id", Some("confidential"));
    let (_, location, _) = setup.post("/auth", &confidential).await;
    assert!(location.contains("?code="), "{location}");

    // So may one that is exempted by its setting.
    setup
        .update_client("public", json!({"pkce_optional": true}))
        .await;
    let (_, location, _) = setup.post("/auth", &plain).await;
    assert!(location.contains("?code="), "{location}");
}

#[tokio::test]
async fn what_is_disabled_does_not_sign_in() {
    let setup = Setup::new().await;
    setup.disable_alice().await;
    let (status, _, _) = setup.post("/auth", &LOGIN).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let setup = Setup::new().await;
    setup.disable_client("public").await;
    let (status, _, _) = setup.post("/auth", &LOGIN).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let setup = Setup::new().await;
    let update: RealmUpdateRequest =
        serde_json::from_value(json!({"enabled": false})).expect("an update");
    setup
        .state
        .realms
        .update("r", update)
        .await
        .expect("updated");
    let (status, _, _) = setup.post("/auth", &LOGIN).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn an_empty_password_is_no_password() {
    let setup = Setup::new().await;
    let user: CreateUserRequest =
        serde_json::from_value(json!({"username": "carol", "password": ""})).expect("a user");
    setup.state.users.create("r", user).await.expect("a user");
    let form = with(&LOGIN, "username", Some("carol"));
    let form = with(&form, "password", Some(""));
    let (status, _, _) = setup.post("/auth", &form).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

// ── Pushed authorization requests ────────────────────────────────────────────

async fn pushed(setup: &Setup, realm: &str, stored: &[(&str, &str)], exp_unix: i64) -> String {
    let request_uri = format!("urn:ietf:params:oauth:request_uri:{}", Uuid::new_v4());
    setup
        .state
        .par
        .put(ParRecord {
            request_uri: request_uri.clone(),
            client_id: "public".into(),
            realm: realm.into(),
            stored_request: serde_urlencoded::to_string(stored).expect("a query"),
            exp_unix,
        })
        .await;
    request_uri
}

#[tokio::test]
async fn a_pushed_request_belongs_to_its_realm_and_client() {
    let setup = Setup::new().await;
    let stored = &LOGIN[..7];
    let good = pushed(&setup, "r", stored, now() + 60).await;
    let query = [("client_id", "public"), ("request_uri", good.as_str())];
    assert_eq!(setup.get(&query).await.0, StatusCode::OK);

    let another_realm = pushed(&setup, "other", stored, now() + 60).await;
    let expired = pushed(&setup, "r", stored, now() - 1).await;
    let another_client = pushed(&setup, "r", stored, now() + 60).await;
    for (client_id, request_uri) in [
        ("public", another_realm.as_str()),
        ("public", expired.as_str()),
        ("confidential", another_client.as_str()),
        // Used already.
        ("public", good.as_str()),
        // A request object somewhere else.
        ("public", "https://example.org/request"),
    ] {
        let query = [("client_id", client_id), ("request_uri", request_uri)];
        let (status, location, _) = setup.get(&query).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{client_id} {request_uri}");
        assert_eq!(location, "");
    }
}

#[tokio::test]
async fn a_request_is_pushed_by_its_client_for_its_address() {
    let setup = Setup::new().await;
    let path = "/ext/par/request";
    let request = |client: &'static str| with(&LOGIN[..7], "client_id", Some(client));
    let status = |form: Vec<(&'static str, &'static str)>| {
        let setup = &setup;
        async move { setup.post(path, &form).await.0 }
    };
    assert_eq!(status(request("public")).await, StatusCode::CREATED);
    let elsewhere = with(
        &request("public"),
        "redirect_uri",
        Some("https://example.org/cb"),
    );
    assert_eq!(status(elsewhere).await, StatusCode::BAD_REQUEST);

    // RFC 9126 section 2.1: the client authenticates as at the token
    // endpoint.
    let confidential = request("confidential");
    assert_eq!(status(confidential.clone()).await, StatusCode::UNAUTHORIZED);
    let wrong = with(&confidential, "client_secret", Some("wrong"));
    assert_eq!(status(wrong).await, StatusCode::UNAUTHORIZED);
    let right = with(&confidential, "client_secret", Some("s+cr%t"));
    assert_eq!(status(right).await, StatusCode::CREATED);
}

// ── Client authentication ────────────────────────────────────────────────────

#[tokio::test]
async fn a_client_authenticates_with_its_secret() {
    let setup = Setup::new().await;
    let status = |client: &'static str, secret: Option<&'static str>| {
        let form = with(
            &[("token", "t"), ("client_id", client)],
            "client_secret",
            secret,
        );
        let setup = &setup;
        async move { setup.post("/revoke", &form).await.0 }
    };
    assert_eq!(status("confidential", Some("s+cr%t")).await, StatusCode::OK);
    assert_eq!(status("public", None).await, StatusCode::OK);
    for (client, secret) in [
        ("confidential", None),
        ("confidential", Some("")),
        ("confidential", Some("s+cr%")),
        // A confidential client without a secret has nothing to
        // authenticate with.
        ("no-secret", None),
        ("no-secret", Some("")),
        ("nobody", None),
    ] {
        assert_eq!(
            status(client, secret).await,
            StatusCode::UNAUTHORIZED,
            "{client} {secret:?}"
        );
    }
    setup.disable_client("public").await;
    assert_eq!(status("public", None).await, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn basic_authentication_is_form_encoded_and_the_only_one() {
    // RFC 6749 sections 2.3 and 2.3.1.
    let setup = Setup::new().await;
    let status = |credentials: &'static str, form: &'static [(&'static str, &'static str)]| {
        let request = post("/revoke", form)
            .header(
                header::AUTHORIZATION,
                format!("Basic {}", STANDARD.encode(credentials)),
            )
            .body(encode(form))
            .expect("a request");
        let setup = &setup;
        async move { setup.send(request).await.0 }
    };
    let token: &[_] = &[("token", "t")];
    assert_eq!(
        status("confidential:s%2Bcr%25t", token).await,
        StatusCode::OK
    );
    // As many clients send it.
    assert_eq!(status("confidential:s+cr%t", token).await, StatusCode::OK);
    assert_eq!(
        status("confidential:s", token).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        status("confidential", token).await,
        StatusCode::UNAUTHORIZED
    );
    let twice: &[_] = &[("token", "t"), ("client_secret", "s+cr%t")];
    assert_eq!(
        status("confidential:s%2Bcr%25t", twice).await,
        StatusCode::UNAUTHORIZED
    );
    let another: &[_] = &[("token", "t"), ("client_id", "public")];
    assert_eq!(
        status("confidential:s%2Bcr%25t", another).await,
        StatusCode::UNAUTHORIZED
    );
}

// ── Authorization codes ──────────────────────────────────────────────────────

const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";

fn code(challenge: Option<String>) -> AuthorizationCode {
    AuthorizationCode {
        code: "code-1".into(),
        realm: "r".into(),
        client_id: "public".into(),
        user_sub: "sub".into(),
        redirect_uri: CALLBACK.into(),
        scope: "openid".into(),
        state: None,
        nonce: None,
        code_challenge_method: challenge.as_ref().map(|_| PkceMethod::S256),
        code_challenge: challenge,
        holder: None,
        exp_unix: 1000,
    }
}

const REDEMPTION: CodeRedemption<'static> = CodeRedemption {
    code: "code-1",
    realm: "r",
    client_id: "public",
    redirect_uri: CALLBACK,
    code_verifier: Some(VERIFIER),
};

#[tokio::test]
async fn a_code_is_redeemed_by_whom_it_was_issued_to() {
    let challenge = || Some(compute_challenge(VERIFIER, PkceMethod::S256));
    let redeem = |issued: AuthorizationCode, redemption: CodeRedemption<'static>, at: i64| async move {
        let store = AuthorizationCodeStore::new();
        store.put(issued).await;
        let result = store
            .redeem(&redemption, at)
            .await
            .map(|code| code.user_sub);
        // Right or wrong, a code is good for one try (RFC 6749 section
        // 4.1.2).
        assert_eq!(store.len().await, 0);
        result
    };
    assert_eq!(
        redeem(code(challenge()), REDEMPTION, 999).await,
        Ok("sub".into())
    );
    assert!(redeem(code(challenge()), REDEMPTION, 1000).await.is_err());
    for other in [
        CodeRedemption {
            realm: "other",
            ..REDEMPTION
        },
        CodeRedemption {
            client_id: "confidential",
            ..REDEMPTION
        },
        CodeRedemption {
            redirect_uri: "https://app.example.com/",
            ..REDEMPTION
        },
        CodeRedemption {
            code_verifier: None,
            ..REDEMPTION
        },
        CodeRedemption {
            code_verifier: Some(CALLBACK),
            ..REDEMPTION
        },
    ] {
        assert_eq!(
            redeem(code(challenge()), other, 0).await,
            Err("invalid_grant")
        );
    }
    // Without a challenge there is nothing to verify, and a verifier says
    // that the client had sent one.
    let plain = CodeRedemption {
        code_verifier: None,
        ..REDEMPTION
    };
    assert!(redeem(code(None), plain, 0).await.is_ok());
    assert!(redeem(code(None), REDEMPTION, 0).await.is_err());
}

/// Nobody has come back with it: it goes with the next one that is issued.
#[tokio::test]
async fn a_code_that_nobody_redeems_is_not_kept() {
    let store = AuthorizationCodeStore::new();
    let named = |name: &str, exp_unix: i64| AuthorizationCode {
        code: name.into(),
        exp_unix,
        ..code(None)
    };
    store.put(named("old", now() - 1)).await;
    store.put(named("good", now() + 60)).await;
    assert_eq!(store.len().await, 1);
    store.put(named("next", now() + 60)).await;
    assert_eq!(store.len().await, 2);
    assert!(store.take("good").await.is_some());
}

/// RFC 6749, section 4.1.2: what a code has begun ends when it comes again.
#[tokio::test]
async fn a_code_that_comes_again_is_noticed_at_any_time() {
    let store = AuthorizationCodeStore::new();
    let redemption = CodeRedemption {
        code_verifier: None,
        ..REDEMPTION
    };
    let session = uuid::Uuid::new_v4();
    // After the session has begun.
    store.put(code(None)).await;
    assert!(store.redeem(&redemption, 0).await.is_ok());
    assert!(store.has_begun("code-1", session).await);
    assert_eq!(store.begun_by("code-1").await, Some(session));
    // Before that: the session is not to go on.
    store.put(code(None)).await;
    assert!(store.redeem(&redemption, 0).await.is_ok());
    assert!(store.redeem(&redemption, 0).await.is_err());
    assert_eq!(store.begun_by("code-1").await, None);
    assert!(!store.has_begun("code-1", session).await);
    // Nobody has issued this one.
    assert_eq!(store.begun_by("code-2").await, None);
}

// ── Device authorization ─────────────────────────────────────────────────────

async fn device(setup: &Setup, client_id: &str, status: DeviceStatus, exp_unix: i64) {
    setup
        .state
        .devices
        .put(DeviceAuthorization {
            device_code: "device-1".into(),
            user_code: "USER-1".into(),
            realm: "r".into(),
            client_id: client_id.into(),
            scope: "openid".into(),
            exp_unix,
            interval: 0,
            status,
            approved_user_sub: None,
            last_poll_unix: 0,
        })
        .await;
}

const APPROVE: [(&str, &str); 3] = [
    ("user_code", "USER-1"),
    ("username", "alice"),
    ("password", "pw"),
];

const DEVICE_TOKEN: [(&str, &str); 3] = [
    ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
    ("device_code", "device-1"),
    ("client_id", "public"),
];

#[tokio::test]
async fn a_device_code_gives_one_token() {
    let setup = Setup::new().await;
    device(&setup, "public", DeviceStatus::Pending, now() + 60).await;
    let approve = setup.post("/auth/device/approve", &APPROVE).await;
    assert_eq!(approve.0, StatusCode::OK);
    let first = setup.post("/token/device", &DEVICE_TOKEN).await;
    assert_eq!(first.0, StatusCode::OK);
    let (status, _, body) = setup.post("/token/device", &DEVICE_TOKEN).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "invalid_grant");
}

#[tokio::test]
async fn a_device_is_approved_while_it_waits() {
    for (status, exp) in [
        (DeviceStatus::Pending, now() - 1),
        (DeviceStatus::Denied, now() + 60),
        (DeviceStatus::Expired, now() + 60),
        (DeviceStatus::Approved, now() + 60),
    ] {
        let setup = Setup::new().await;
        device(&setup, "public", status, exp).await;
        let (answer, _, _) = setup.post("/auth/device/approve", &APPROVE).await;
        assert_eq!(answer, StatusCode::BAD_REQUEST, "{status:?}");
        let stored = setup.state.devices.get_by_device("device-1").await;
        assert_eq!(stored.expect("stored").approved_user_sub, None);
    }
    let setup = Setup::new().await;
    device(&setup, "public", DeviceStatus::Pending, now() + 60).await;
    setup.disable_alice().await;
    let (answer, _, _) = setup.post("/auth/device/approve", &APPROVE).await;
    assert_eq!(answer, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_confidential_client_authenticates_for_the_device_grant() {
    // RFC 8628 sections 3.1 and 3.4.
    let setup = Setup::new().await;
    device(&setup, "confidential", DeviceStatus::Pending, now() + 60).await;
    let start = [("client_id", "confidential")];
    let poll = with(&DEVICE_TOKEN, "client_id", Some("confidential"));
    for (path, form) in [("/auth/device", start.to_vec()), ("/token/device", poll)] {
        let (_, _, body) = setup.post(path, &form).await;
        assert_eq!(body["error"], "invalid_client", "{path}");
        let form = with(&form, "client_secret", Some("s+cr%t"));
        let (_, _, body) = setup.post(path, &form).await;
        assert_ne!(body["error"], "invalid_client", "{path}");
    }
}

/// How many of `answers` are a token.
fn tokens(answers: Vec<(StatusCode, String, Value)>) -> usize {
    let token = |answer: &&(StatusCode, String, Value)| answer.2["access_token"].is_string();
    answers.iter().filter(token).count()
}

/// Sends `forms` to `paths` at the same time.
async fn at_once(
    setup: &Arc<Setup>,
    requests: Vec<(&'static str, Vec<(&'static str, &'static str)>)>,
) -> Vec<(StatusCode, String, Value)> {
    let start = Arc::new(tokio::sync::Barrier::new(requests.len()));
    let running: Vec<_> = requests
        .into_iter()
        .map(|(path, form)| {
            let (setup, start) = (setup.clone(), start.clone());
            tokio::spawn(async move {
                start.wait().await;
                setup.post(path, &form).await
            })
        })
        .collect();
    let mut answers = Vec::new();
    for request in running {
        answers.push(request.await.expect("an answer"));
    }
    answers
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn polls_at_the_same_time_get_one_token() {
    let setup = Arc::new(Setup::new().await);
    for _ in 0..400 {
        device(&setup, "public", DeviceStatus::Approved, now() + 60).await;
        let mut approved = setup.state.devices.take("device-1").await.expect("stored");
        approved.approved_user_sub = Some("sub".into());
        setup.state.devices.put(approved).await;
        let polls = vec![("/token/device", DEVICE_TOKEN.to_vec()); 4];
        assert_eq!(tokens(at_once(&setup, polls).await), 1);
        assert_eq!(setup.state.devices.len().await, 0);

        ciba(&setup, CibaStatus::Approved, now() + 60).await;
        let polls = vec![("/token/ciba", CIBA_TOKEN.to_vec()); 4];
        assert_eq!(tokens(at_once(&setup, polls).await), 1);
        assert_eq!(setup.state.ciba.len().await, 0);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_of_the_user_stays() {
    let setup = Arc::new(Setup::new().await);
    let deny = with(&CIBA_APPROVE, "approve", Some("false"));
    for _ in 0..400 {
        ciba(&setup, CibaStatus::Pending, now() + 60).await;
        let mut requests = vec![("/token/ciba", CIBA_TOKEN.to_vec()); 3];
        requests.push(("/ext/ciba/approve", deny.clone()));
        at_once(&setup, requests).await;
        let stored = setup.state.ciba.get("request-1").await.expect("stored");
        assert_eq!(stored.status, CibaStatus::Denied);
    }
}

#[tokio::test]
async fn what_is_used_up_is_not_put_back() {
    let setup = Setup::new().await;
    device(&setup, "public", DeviceStatus::Pending, now() + 60).await;
    let used = setup.state.devices.take("device-1").await.expect("stored");
    setup.state.devices.update(used).await;
    assert_eq!(setup.state.devices.len().await, 0);
    ciba(&setup, CibaStatus::Pending, now() + 60).await;
    let used = setup.state.ciba.take("request-1").await.expect("stored");
    setup.state.ciba.update(used).await;
    assert_eq!(setup.state.ciba.len().await, 0);
}

#[tokio::test]
async fn a_refusal_names_the_scheme_the_client_used() {
    // RFC 6749 section 5.2.
    let setup = Setup::new().await;
    let form: &[_] = &[("token", "t")];
    let request = post("/revoke", form)
        .header(header::AUTHORIZATION, "Basic bm8=")
        .body(encode(form))
        .expect("a request");
    let response = setup.app().oneshot(request).await.expect("an answer");
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let scheme = response.headers().get(header::WWW_AUTHENTICATE);
    let scheme = scheme.expect("the header").to_str().expect("text");
    assert!(scheme.starts_with("Basic "), "{scheme}");
}

// ── CIBA ─────────────────────────────────────────────────────────────────────

async fn ciba(setup: &Setup, status: CibaStatus, exp_unix: i64) {
    setup
        .state
        .ciba
        .put(CibaRequest {
            auth_req_id: "request-1".into(),
            realm: "r".into(),
            client_id: "confidential".into(),
            user_sub: setup.alice.to_string(),
            scope: "openid".into(),
            exp_unix,
            interval: 0,
            status,
            last_poll_unix: 0,
        })
        .await;
}

const CIBA_APPROVE: [(&str, &str); 4] = [
    ("auth_req_id", "request-1"),
    ("approve", "true"),
    ("username", "alice"),
    ("password", "pw"),
];

const CIBA_TOKEN: [(&str, &str); 4] = [
    ("grant_type", "urn:openid:params:grant-type:ciba"),
    ("auth_req_id", "request-1"),
    ("client_id", "confidential"),
    ("client_secret", "s+cr%t"),
];

#[tokio::test]
async fn the_user_of_the_request_approves_it() {
    let setup = Setup::new().await;
    ciba(&setup, CibaStatus::Pending, now() + 60).await;
    let path = "/ext/ciba/approve";
    for form in [
        CIBA_APPROVE[..2].to_vec(),
        with(&CIBA_APPROVE, "password", Some("wrong")),
        with(&CIBA_APPROVE, "username", Some("bob")),
    ] {
        let (status, _, _) = setup.post(path, &form).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{form:?}");
    }
    let (_, _, body) = setup.post("/token/ciba", &CIBA_TOKEN).await;
    assert_eq!(body["error"], "authorization_pending");

    assert_eq!(setup.post(path, &CIBA_APPROVE).await.0, StatusCode::OK);
    let (status, _, _) = setup.post("/token/ciba", &CIBA_TOKEN).await;
    assert_eq!(status, StatusCode::OK);
    // One request, one token.
    let (_, _, body) = setup.post("/token/ciba", &CIBA_TOKEN).await;
    assert_eq!(body["error"], "invalid_grant");
}

#[tokio::test]
async fn a_request_that_does_not_wait_is_not_approved() {
    for (status, exp) in [
        (CibaStatus::Pending, now() - 1),
        (CibaStatus::Denied, now() + 60),
        (CibaStatus::Expired, now() + 60),
    ] {
        let setup = Setup::new().await;
        ciba(&setup, status, exp).await;
        let (answer, _, _) = setup.post("/ext/ciba/approve", &CIBA_APPROVE).await;
        assert_eq!(answer, StatusCode::BAD_REQUEST, "{status:?}");
    }
}

#[tokio::test]
async fn ciba_is_for_clients_that_authenticate() {
    // CIBA Core section 7.1.
    let setup = Setup::new().await;
    let form = [("client_id", "confidential"), ("login_hint", "alice")];
    let (_, _, body) = setup.post("/ext/ciba/auth", &form).await;
    assert_eq!(body["error"], "invalid_client");
    let good = with(&form, "client_secret", Some("s+cr%t"));
    let (status, _, _) = setup.post("/ext/ciba/auth", &good).await;
    assert_eq!(status, StatusCode::OK);
    let public = with(&form, "client_id", Some("public"));
    let (_, _, body) = setup.post("/ext/ciba/auth", &public).await;
    assert_eq!(body["error"], "unauthorized_client");

    ciba(&setup, CibaStatus::Pending, now() + 60).await;
    let (_, _, body) = setup.post("/token/ciba", &CIBA_TOKEN[..3]).await;
    assert_eq!(body["error"], "invalid_client");
}

#[tokio::test]
async fn a_ciba_request_names_a_user_in_one_supported_way() {
    let setup = Setup::new().await;
    let base = [
        ("client_id", "confidential"),
        ("client_secret", "s+cr%t"),
        ("login_hint", "alice"),
    ];
    for hint in ["id_token_hint", "login_hint_token"] {
        // Not verified here, so not supported; and one hint only.
        for form in [
            with(&with(&base, "login_hint", None), hint, Some("a.b.c")),
            with(&base, hint, Some("a.b.c")),
        ] {
            let (status, _, body) = setup.post("/ext/ciba/auth", &form).await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert_eq!(body["error"], "invalid_request", "{form:?}");
        }
    }
}

// ── Token exchange ───────────────────────────────────────────────────────────

mod exchange {
    use super::*;
    use cave_auth::token_exchange::grant::GRANT_TYPE;
    use cave_auth::token_exchange::{
        ExchangeError, ExchangePolicy, ExchangeRequest, MayAct, SubjectTokenType,
        SubjectTokenVerifier, TokenExchanger, VerifiedToken,
    };

    fn may_act(sub: &str) -> MayAct {
        MayAct {
            sub: sub.into(),
            iss: Some("https://idp.example.com".into()),
            client_id: None,
        }
    }

    struct Only(&'static str);

    impl SubjectTokenVerifier for Only {
        fn verify(
            &self,
            token: &str,
            _: SubjectTokenType,
            now: chrono::DateTime<chrono::Utc>,
        ) -> Result<VerifiedToken, String> {
            let claims = token.split('.').nth(1).ok_or("no claims")?;
            let claims = base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(claims)
                .map_err(|e| e.to_string())?;
            let claims: Value = serde_json::from_slice(&claims).map_err(|e| e.to_string())?;
            if token.ends_with(self.0) {
                Ok(VerifiedToken {
                    subject: claims["sub"].as_str().unwrap_or_default().to_owned(),
                    issuer: None,
                    expires_at: now + chrono::Duration::hours(1),
                    issued_to: Some("app".into()),
                    audience: vec![],
                    bound_to: None,
                    may_act: (claims["sub"] == "alice").then(|| may_act("svc")),
                    act: None,
                })
            } else {
                Err("another signature".into())
            }
        }
    }

    fn token(sub: &str, signature: &str) -> String {
        let part =
            |json: Value| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(json.to_string());
        format!(
            "{}.{}.{signature}",
            part(json!({"alg": "RS256"})),
            part(json!({"sub": sub}))
        )
    }

    fn request(subject: String, actor: Option<String>) -> ExchangeRequest {
        let access_token = SubjectTokenType::AccessToken.as_uri().to_owned();
        ExchangeRequest {
            grant_type: GRANT_TYPE.into(),
            client_id: "app".into(),
            subject_token: subject,
            subject_token_type: access_token.clone(),
            actor_token_type: actor.as_ref().map(|_| access_token),
            actor_token: actor,
            requested_token_type: None,
            audience: vec!["api".into()],
            resource: vec![],
            scope: vec![],
            proven_key: None,
        }
    }

    fn policy() -> ExchangePolicy {
        let policy = ExchangePolicy::new();
        policy.allow("app", "api");
        policy
    }

    #[test]
    fn both_tokens_are_verified() {
        // RFC 8693 section 2.1.
        let now = chrono::Utc::now();
        let exchanger = TokenExchanger::new("https://idp.example.com", 300)
            .with_verifier(Arc::new(Only("good")));
        let exchange = |request| exchanger.exchange(request, &policy(), now);
        let good = exchange(request(token("alice", "good"), Some(token("svc", "good"))));
        assert_eq!(good.expect("exchanged").claims.sub, "alice");
        for bad in [
            request(token("alice", "bad"), None),
            request(token("alice", "good"), Some(token("svc", "bad"))),
        ] {
            assert!(matches!(exchange(bad), Err(ExchangeError::NotVerified(_))));
        }
    }

    #[test]
    fn the_subject_is_the_one_the_verifier_names() {
        struct Names(&'static str);
        impl SubjectTokenVerifier for Names {
            fn verify(
                &self,
                token: &str,
                _: SubjectTokenType,
                now: chrono::DateTime<chrono::Utc>,
            ) -> Result<VerifiedToken, String> {
                Ok(VerifiedToken {
                    subject: format!("{}{token}", self.0),
                    issuer: Some("https://idp.example.com".into()),
                    expires_at: now + chrono::Duration::hours(1),
                    issued_to: Some("app".into()),
                    audience: vec![],
                    bound_to: None,
                    may_act: (token == "one").then(|| may_act("is-two")),
                    act: None,
                })
            }
        }
        let exchange = |name, subject: &str, actor: Option<&str>| {
            TokenExchanger::new("https://idp.example.com", 300)
                .with_verifier(Arc::new(Names(name)))
                .exchange(
                    request(subject.into(), actor.map(str::to_owned)),
                    &policy(),
                    chrono::Utc::now(),
                )
        };
        // The texts have a form that only the verifier knows.
        let claims = exchange("is-", "one", Some("two"))
            .expect("exchanged")
            .claims;
        assert_eq!(claims.sub, "is-one");
        let actor = claims.act.expect("an actor");
        assert_eq!(actor.sub, "is-two");
        assert_eq!(actor.iss.as_deref(), Some("https://idp.example.com"));
        // A token about nobody is not exchanged.
        struct Nobody;
        impl SubjectTokenVerifier for Nobody {
            fn verify(
                &self,
                _: &str,
                _: SubjectTokenType,
                now: chrono::DateTime<chrono::Utc>,
            ) -> Result<VerifiedToken, String> {
                Ok(VerifiedToken {
                    subject: String::new(),
                    issuer: None,
                    expires_at: now + chrono::Duration::hours(1),
                    issued_to: Some("app".into()),
                    audience: vec![],
                    bound_to: None,
                    may_act: None,
                    act: None,
                })
            }
        }
        let result = TokenExchanger::new("https://idp.example.com", 300)
            .with_verifier(Arc::new(Nobody))
            .exchange(
                request(token("alice", "good"), None),
                &policy(),
                chrono::Utc::now(),
            );
        assert!(matches!(result, Err(ExchangeError::NotVerified(_))));
    }

    #[test]
    fn without_a_verifier_nothing_is_exchanged() {
        let exchanger = TokenExchanger::new("https://idp.example.com", 300);
        let result = exchanger.exchange(
            request(token("alice", "good"), None),
            &policy(),
            chrono::Utc::now(),
        );
        assert!(matches!(result, Err(ExchangeError::NotVerified(_))));
    }

    #[test]
    fn a_resource_is_a_target_like_an_audience() {
        let exchanger = TokenExchanger::new("https://idp.example.com", 300)
            .with_verifier(Arc::new(Only("good")));
        let exchange = |audience: &[&str], resource: &[&str]| {
            let mut request = request(token("carol", "good"), None);
            request.audience = audience.iter().map(|&s| s.to_owned()).collect();
            request.resource = resource.iter().map(|&s| s.to_owned()).collect();
            exchanger.exchange(request, &policy(), chrono::Utc::now())
        };
        let other = "https://other.example.com";
        assert!(exchange(&["api"], &[]).is_ok());
        assert!(exchange(&[], &["api"]).is_ok());
        for (audience, resource) in [(&[][..], &[other][..]), (&["api"], &[other])] {
            assert!(matches!(
                exchange(audience, resource),
                Err(ExchangeError::PolicyDenied(_, _))
            ));
        }
    }
}

// ── WS-Federation ────────────────────────────────────────────────────────────

mod wsfed {
    use super::*;
    use cave_auth::wsfed::endpoints::{AuthenticatedSubject, Authenticator, WsFedState, router};

    #[derive(Debug)]
    struct SignedIn;

    impl Authenticator for SignedIn {
        fn authenticate(&self, _: &str) -> Option<AuthenticatedSubject> {
            Some(AuthenticatedSubject {
                name_id: "alice".into(),
                attributes: Default::default(),
            })
        }
    }

    async fn status(query: &[(&str, &str)]) -> StatusCode {
        let app = router(WsFedState {
            issuer: "https://idp.example.com/wsfed".into(),
            signing_key_pkcs8_der: None,
            authenticator: Arc::new(SignedIn),
        });
        let query = serde_urlencoded::to_string(query).expect("a query");
        let request = Request::builder()
            .uri(format!("/r?{query}"))
            .body(Body::empty())
            .expect("a request");
        app.oneshot(request).await.expect("an answer").status()
    }

    #[tokio::test]
    async fn an_assertion_goes_to_the_party_it_is_for() {
        let sign_in = |realm: &'static str, reply: Option<&'static str>| {
            let query = with(&[("wa", "wsignin1.0"), ("wtrealm", realm)], "wreply", reply);
            async move { status(&query).await }
        };
        let party = "https://app.example.com/wsfed";
        let same = "https://app.example.com/signed-in";
        assert_eq!(sign_in(party, None).await, StatusCode::OK);
        assert_eq!(sign_in(party, Some(same)).await, StatusCode::OK);
        for reply in [
            "https://example.org/",
            "http://app.example.com/signed-in",
            "https://app.example.com:8443/",
            "https://app.example.com.example.org/",
            "https://app.example.com@example.org/",
            "javascript:void(0)",
            "/relative",
        ] {
            assert_eq!(
                sign_in(party, Some(reply)).await,
                StatusCode::BAD_REQUEST,
                "{reply}"
            );
        }
        // A name says nothing about an address.
        assert_eq!(
            sign_in("urn:example:app", Some(same)).await,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            sign_in("urn:example:app", None).await,
            StatusCode::BAD_REQUEST
        );
    }

    #[tokio::test]
    async fn sign_out_does_not_lead_somewhere_else() {
        let sign_out = |reply: Option<&'static str>| {
            let query = with(&[("wa", "wsignout1.0")], "wreply", reply);
            async move { status(&query).await }
        };
        assert_eq!(sign_out(None).await, StatusCode::SEE_OTHER);
        let elsewhere = Some("https://example.org/");
        assert_eq!(sign_out(elsewhere).await, StatusCode::BAD_REQUEST);
    }
}

// ── Personal access tokens and LDAP ──────────────────────────────────────────

#[test]
fn a_scope_with_a_wildcard_ends_at_the_colon() {
    let token: cave_auth::pat::PersonalAccessToken = serde_json::from_value(json!({
        "id": Uuid::nil(), "user_id": Uuid::nil(), "tenant_id": "t", "name": "n",
        "token_hash": "", "scopes": ["flags:*"], "expires_at": null,
        "created_at": "2026-01-01T00:00:00Z", "last_used_at": null, "revoked": false,
    }))
    .expect("a token");
    assert!(token.has_scope("flags:read"));
    assert!(!token.has_scope("flags-admin:write"));
    assert!(!token.has_scope("flagship:read"));
    assert!(!token.has_scope("flags"));
}

#[test]
fn a_name_without_a_password_is_not_bound() {
    // RFC 4513 section 5.1.2: a server answers that with success and has
    // authenticated nobody.
    use cave_auth::ldap::LdapError;
    use cave_auth::ldap::storage_provider::{
        InMemoryDirectory, LdapStorageConfig, LdapStorageProvider, LdapTransport,
    };
    struct Success;
    impl LdapTransport for Success {
        fn round_trip(&mut self, _: &[u8]) -> Result<Vec<u8>, LdapError> {
            Ok(vec![
                0x30, 0x0c, 0x02, 0x01, 0x01, 0x61, 0x07, 0x0a, 0x01, 0x00, 0x04, 0x00, 0x04, 0x00,
            ])
        }
    }
    let bind = |password: &str| {
        let mut config = LdapStorageConfig::openldap_default("dc=example,dc=com");
        config.bind_password = password.into();
        LdapStorageProvider::new(config, InMemoryDirectory::new()).bind(&mut Success)
    };
    assert!(bind("password").is_ok());
    assert!(bind("").is_err());
}
