// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The `jwt` plugin on a route: what reaches the service behind it, with which
//! headers, and what does not. The settings are those of Kong's `jwt` plugin.

use axum::extract::Request;
use axum::http::{HeaderMap, StatusCode};
use axum::{Json, Router};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use cave_gateway::models::{
    AclGroup, Consumer, JwtAlgorithm, JwtCredential, Plugin, Protocol, Route, Service,
};
use cave_gateway::plugins::PluginCtx;
use cave_gateway::{GatewayState, admin_router, proxy_router};
use chrono::Utc;
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use uuid::Uuid;

/// Not a secret of anything but these tests.
const SECRET: &str = "a text that only this test signs with";
const KEY: &str = "key-of-alice";

/// A gateway with one route, whose service answers with the headers it got.
struct Gateway {
    address: SocketAddr,
    admin: SocketAddr,
    state: Arc<GatewayState>,
    alice: Consumer,
    served: Arc<AtomicUsize>,
}

async fn listen(app: Router) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = app.into_make_service_with_connect_info::<SocketAddr>();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    address
}

impl Gateway {
    async fn new(config: Value) -> Self {
        let served = Arc::new(AtomicUsize::new(0));
        let count = served.clone();
        let service = listen(Router::new().fallback(move |request: Request| {
            count.fetch_add(1, Ordering::SeqCst);
            async move { Json(texts(request.headers())) }
        }))
        .await;

        let state = GatewayState::new();
        let mut echo = Service::new("127.0.0.1".into(), service.port(), Protocol::Http);
        echo.name = Some("echo".into());
        let mut route = Route::new(echo.id);
        route.paths = Some(vec!["/".into()]);
        state.store.insert_service(echo);
        state.store.insert_route(route);
        let address = listen(proxy_router(state.clone())).await;
        let admin = listen(admin_router(state.clone())).await;
        let alice = Consumer::new(Some("alice".into()), Some("4711".into()));
        state.store.insert_consumer(alice.clone());
        let gateway = Self {
            address,
            admin,
            state,
            alice,
            served,
        };
        gateway.plugin("jwt", config);
        gateway.credential(KEY, JwtAlgorithm::HS256, Some(SECRET), None);
        gateway
    }

    fn plugin(&self, name: &str, config: Value) {
        let plugin = Plugin::new(name.into(), config);
        self.state.store.plugins.insert(plugin.id, plugin);
    }

    fn credential(
        &self,
        key: &str,
        algorithm: JwtAlgorithm,
        secret: Option<&str>,
        public: Option<&str>,
    ) {
        let credential = JwtCredential {
            id: Uuid::new_v4(),
            consumer_id: self.alice.id,
            algorithm,
            key: key.into(),
            rsa_public_key: public.map(str::to_owned),
            secret: secret.map(str::to_owned),
            tags: Vec::new(),
            created_at: Utc::now(),
        };
        let store = &self.state.store;
        store.jwt_key_idx.insert(key.into(), credential.id);
        store.jwt_creds.insert(credential.id, credential);
    }

    /// A call of the admin API: the status and the body.
    async fn admin(&self, method: &str, path: &str, body: Value) -> (u16, Value) {
        let url = format!("http://{}/admin/v1/{path}", self.admin);
        let method = method.parse().unwrap();
        let request = reqwest::Client::new().request(method, url).json(&body);
        let answer = request.send().await.unwrap();
        let status = answer.status().as_u16();
        (status, answer.json().await.unwrap_or_default())
    }

    /// The status, the `WWW-Authenticate` header, and the body.
    async fn send(&self, path: &str, headers: &[(&str, &str)]) -> (StatusCode, String, Value) {
        self.send_as(reqwest::Method::GET, path, headers).await
    }

    async fn send_as(
        &self,
        method: reqwest::Method,
        path: &str,
        headers: &[(&str, &str)],
    ) -> (StatusCode, String, Value) {
        let url = format!("http://{}{path}", self.address);
        let mut request = reqwest::Client::new().request(method, url);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let answer = request.send().await.unwrap();
        let challenge = texts(answer.headers())["www-authenticate"].clone();
        (
            answer.status(),
            challenge.as_str().unwrap_or_default().to_owned(),
            answer.json().await.unwrap(),
        )
    }

    /// The headers that the service sees of a request with `headers`.
    async fn passes(&self, path: &str, headers: &[(&str, &str)]) -> Value {
        let before = self.served.load(Ordering::SeqCst);
        let (status, _, seen) = self.send(path, headers).await;
        assert_eq!(status, StatusCode::OK, "{path} {headers:?}: {seen}");
        assert_eq!(self.served.load(Ordering::SeqCst), before + 1);
        seen
    }

    /// The service sees nothing of the request, and the answer does not say
    /// why. Returns the `WWW-Authenticate` header.
    async fn halts(&self, path: &str, headers: &[(&str, &str)]) -> String {
        let before = self.served.load(Ordering::SeqCst);
        let (status, challenge, body) = self.send(path, headers).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path} {headers:?}");
        assert_eq!(body, json!({"message": "Unauthorized"}));
        assert_eq!(self.served.load(Ordering::SeqCst), before);
        challenge
    }
}

fn texts(headers: &HeaderMap) -> Value {
    headers
        .iter()
        .map(|(name, value)| (name.to_string(), value.to_str().unwrap().into()))
        .collect::<serde_json::Map<_, _>>()
        .into()
}

fn sign(claims: &Value, secret: &[u8]) -> String {
    let Ok(key) = EncodingKey::from_secret(secret) else {
        // The library does not sign with an empty key. Others do.
        let part = |value: serde_json::Value| URL_SAFE_NO_PAD.encode(value.to_string());
        let text = format!(
            "{}.{}",
            part(json!(Header::default())),
            part(claims.clone())
        );
        let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, secret);
        let signature = ring::hmac::sign(&key, text.as_bytes());
        return format!("{text}.{}", URL_SAFE_NO_PAD.encode(signature));
    };
    encode(&Header::default(), claims, &key).unwrap()
}

/// A token of alice with `exp` in an hour.
fn token() -> String {
    let exp = Utc::now().timestamp() + 3600;
    sign(&json!({"iss": KEY, "exp": exp}), SECRET.as_bytes())
}

fn bearer(token: &str) -> String {
    format!("Bearer {token}")
}

#[tokio::test]
async fn a_token_of_a_consumer_reaches_the_service_with_the_name_of_the_consumer() {
    let gateway = Gateway::new(json!({})).await;
    let seen = gateway
        .passes("/", &[("Authorization", &bearer(&token()))])
        .await;
    assert_eq!(seen["x-consumer-id"], gateway.alice.id.to_string());
    assert_eq!(seen["x-consumer-username"], "alice");
    assert_eq!(seen["x-consumer-custom-id"], "4711");
    assert_eq!(seen["x-credential-identifier"], KEY);
    assert_eq!(seen["x-anonymous-consumer"], Value::Null);
}

/// Who the consumer is, only the gateway says.
#[tokio::test]
async fn headers_about_the_consumer_do_not_come_from_the_client() {
    let gateway = Gateway::new(json!({})).await;
    let nameless = Consumer {
        id: gateway.alice.id,
        ..Consumer::new(None, None)
    };
    gateway.state.store.insert_consumer(nameless);
    let seen = gateway
        .passes(
            "/",
            &[
                ("Authorization", &bearer(&token())),
                ("X-Consumer-ID", "someone"),
                ("X-Consumer-Username", "someone"),
                ("X-Consumer-Custom-ID", "someone"),
                ("X-Credential-Identifier", "someone"),
                ("X-Anonymous-Consumer", "true"),
            ],
        )
        .await;
    assert_eq!(seen["x-credential-identifier"], KEY);
    assert!(!seen.to_string().contains("someone"), "{seen}");
}

#[tokio::test]
async fn what_is_no_good_token_does_not_reach_the_service() {
    let gateway = Gateway::new(json!({})).await;
    assert_eq!(gateway.halts("/", &[]).await, "Bearer");
    let now = Utc::now().timestamp();
    let secret = SECRET.as_bytes();
    let refused = [
        "not-a-token".to_owned(),
        // Signed by nobody who has a credential here.
        sign(&json!({"iss": KEY, "exp": now + 3600}), b"another text"),
        sign(&json!({"iss": KEY, "exp": now + 3600}), b""),
        sign(&json!({"iss": "key-of-nobody", "exp": now + 3600}), secret),
        sign(&json!({"iss": "", "exp": now + 3600}), secret),
        sign(&json!({"exp": now + 3600}), secret),
        // Not in its time. There is no allowance for clocks.
        sign(&json!({"iss": KEY, "exp": now - 1}), secret),
        sign(&json!({"iss": KEY, "nbf": now + 60}), secret),
    ];
    for token in refused {
        let challenge = gateway
            .halts("/", &[("Authorization", &bearer(&token))])
            .await;
        assert_eq!(challenge, r#"Bearer error="invalid_token""#);
    }
    // Another scheme is no token at all.
    let basic = gateway.halts("/", &[("Authorization", "Basic YTpi")]).await;
    assert_eq!(basic, "Bearer");
}

/// A route where nobody has a credential is closed.
#[tokio::test]
async fn without_a_credential_there_is_no_way_in() {
    let gateway = Gateway::new(json!({})).await;
    let authorization = bearer(&token());
    gateway
        .passes("/", &[("Authorization", &authorization)])
        .await;
    gateway.state.store.jwt_creds.clear();
    gateway
        .halts("/", &[("Authorization", &authorization)])
        .await;
    gateway.state.store.jwt_key_idx.clear();
    gateway
        .halts("/", &[("Authorization", &authorization)])
        .await;
}

#[tokio::test]
async fn a_credential_without_its_consumer_or_its_key_is_none() {
    let gateway = Gateway::new(json!({})).await;
    for secret in [None, Some("")] {
        gateway.credential(KEY, JwtAlgorithm::HS256, secret, None);
        let empty = sign(&json!({"iss": KEY}), b"");
        gateway
            .halts("/", &[("Authorization", &bearer(&empty))])
            .await;
    }
    gateway.credential(KEY, JwtAlgorithm::HS256, Some(SECRET), None);
    let authorization = bearer(&token());
    gateway
        .passes("/", &[("Authorization", &authorization)])
        .await;
    gateway.state.store.delete_consumer(&gateway.alice.id);
    gateway
        .halts("/", &[("Authorization", &authorization)])
        .await;
}

#[tokio::test]
async fn realm_is_part_of_the_challenge() {
    let gateway = Gateway::new(json!({"realm": "example.com"})).await;
    let without = gateway.halts("/", &[]).await;
    assert_eq!(without, r#"Bearer realm="example.com""#);
    let bad = gateway.halts("/", &[("Authorization", "Bearer x")]).await;
    assert_eq!(bad, r#"Bearer realm="example.com" error="invalid_token""#);
}

#[tokio::test]
async fn a_token_may_come_in_the_places_that_are_configured() {
    let gateway = Gateway::new(json!({
        "uri_param_names": ["access"],
        "cookie_names": ["session"],
        "header_names": ["X-Token"],
    }))
    .await;
    let token = token();
    let cookie = format!("other=1; session={token}");
    gateway.passes(&format!("/?access={token}"), &[]).await;
    gateway.passes("/", &[("Cookie", &cookie)]).await;
    gateway.passes("/", &[("X-Token", &bearer(&token))]).await;
    gateway.halts(&format!("/?jwt={token}"), &[]).await;
    gateway
        .halts("/", &[("Authorization", &bearer(&token))])
        .await;

    // The same token twice is one token, two are too many.
    let twice = format!("/?access={token}");
    gateway.passes(&twice, &[("Cookie", &cookie)]).await;
    let other = sign(&json!({"iss": KEY}), SECRET.as_bytes());
    gateway.passes(&format!("/?access={other}"), &[]).await;
    gateway
        .halts(&format!("/?access={other}"), &[("Cookie", &cookie)])
        .await;
}

/// The claim is looked for among the claims first and in the header then.
#[tokio::test]
async fn the_key_claim_has_a_name_and_may_be_in_the_header() {
    let gateway = Gateway::new(json!({"key_claim_name": "kid"})).await;
    let key = EncodingKey::from_secret(SECRET.as_bytes()).unwrap();
    let signed = |kid: &str, claims: Value| {
        let header = Header {
            kid: Some(kid.into()),
            ..Header::default()
        };
        bearer(&encode(&header, &claims, &key).unwrap())
    };
    let in_header = signed(KEY, json!({}));
    gateway.passes("/", &[("Authorization", &in_header)]).await;
    let in_claims = signed("key-of-nobody", json!({"kid": KEY}));
    gateway.passes("/", &[("Authorization", &in_claims)]).await;
    let claims_first = signed(KEY, json!({"kid": "key-of-nobody"}));
    gateway
        .halts("/", &[("Authorization", &claims_first)])
        .await;
    // `iss` is a claim like any other here.
    gateway
        .halts("/", &[("Authorization", &bearer(&token()))])
        .await;
}

#[tokio::test]
async fn a_secret_may_be_written_in_base64() {
    let gateway = Gateway::new(json!({"secret_is_base64": true})).await;
    let secret = [0xfb, 0xff, 0x00, 0x7f, 0x3e, 0x41, 0x42];
    let authorization = bearer(&sign(&json!({"iss": KEY}), &secret));
    for text in [STANDARD.encode(secret), URL_SAFE_NO_PAD.encode(secret)] {
        gateway.credential(KEY, JwtAlgorithm::HS256, Some(&text), None);
        gateway
            .passes("/", &[("Authorization", &authorization)])
            .await;
        let written = bearer(&sign(&json!({"iss": KEY}), text.as_bytes()));
        gateway.halts("/", &[("Authorization", &written)]).await;
    }
    gateway.credential(KEY, JwtAlgorithm::HS256, Some("%%%"), None);
    gateway
        .halts("/", &[("Authorization", &authorization)])
        .await;
}

#[tokio::test]
async fn claims_to_verify_are_required_and_the_lifetime_has_a_limit() {
    let now = Utc::now().timestamp();
    let with = |claims: Value| bearer(&sign(&claims, SECRET.as_bytes()));

    let gateway = Gateway::new(json!({"claims_to_verify": ["exp", "nbf"]})).await;
    let both = with(json!({"iss": KEY, "exp": now + 60, "nbf": now - 60}));
    gateway.passes("/", &[("Authorization", &both)]).await;
    for missing in [
        json!({"iss": KEY, "exp": now + 60}),
        json!({"iss": KEY, "nbf": now - 60}),
    ] {
        gateway
            .halts("/", &[("Authorization", &with(missing))])
            .await;
    }

    let gateway =
        Gateway::new(json!({"claims_to_verify": ["exp"], "maximum_expiration": 300})).await;
    let short = with(json!({"iss": KEY, "exp": now + 200}));
    gateway.passes("/", &[("Authorization", &short)]).await;
    let long = with(json!({"iss": KEY, "exp": now + 3600}));
    gateway.halts("/", &[("Authorization", &long)]).await;

    // Something the plugin cannot check is not passed over in silence.
    let gateway = Gateway::new(json!({"claims_to_verify": ["exp", "tenant"]})).await;
    let tenant = with(json!({"iss": KEY, "exp": now + 60, "tenant": 1}));
    gateway.halts("/", &[("Authorization", &tenant)]).await;
}

#[tokio::test]
async fn preflight_requests_pass_only_where_the_plugin_does_not_run_on_them() {
    for (config, expected) in [
        (json!({}), StatusCode::UNAUTHORIZED),
        (json!({"run_on_preflight": true}), StatusCode::UNAUTHORIZED),
        (json!({"run_on_preflight": false}), StatusCode::OK),
    ] {
        let gateway = Gateway::new(config).await;
        let claimed = [("X-Consumer-Username", "someone")];
        let (status, _, seen) = gateway
            .send_as(reqwest::Method::OPTIONS, "/", &claimed)
            .await;
        assert_eq!(status, expected);
        assert_eq!(seen["x-consumer-username"], Value::Null);
        gateway.halts("/", &[]).await;
    }
}

/// With `anonymous`, a request without a good token goes on as that consumer.
#[tokio::test]
async fn anonymous_is_a_consumer() {
    let gateway = Gateway::new(json!({"anonymous": "guest"})).await;
    // There has to be one.
    gateway.halts("/", &[]).await;

    let guest = Consumer::new(Some("guest".into()), None);
    gateway.state.store.insert_consumer(guest.clone());
    for headers in [vec![], vec![("Authorization", "Bearer x")]] {
        let seen = gateway.passes("/", &headers).await;
        assert_eq!(seen["x-consumer-id"], guest.id.to_string());
        assert_eq!(seen["x-consumer-username"], "guest");
        assert_eq!(seen["x-anonymous-consumer"], "true");
        assert_eq!(seen["x-credential-identifier"], Value::Null);
    }
    let authorization = bearer(&token());
    let seen = gateway
        .passes("/", &[("Authorization", &authorization)])
        .await;
    assert_eq!(seen["x-consumer-username"], "alice");
    assert_eq!(seen["x-anonymous-consumer"], Value::Null);
}

fn staff(consumer: &Consumer) -> AclGroup {
    AclGroup {
        id: Uuid::new_v4(),
        consumer_id: consumer.id,
        group: "staff".into(),
        tags: Vec::new(),
        created_at: Utc::now(),
    }
}

/// Plugins run in the order of Kong, not in the one they were made in: `acl`
/// comes after `jwt` and knows the groups of the consumer.
#[tokio::test]
async fn acl_runs_after_jwt() {
    let authorization = bearer(&token());
    let headers = [("Authorization", authorization.as_str())];
    for _ in 0..25 {
        let gateway = Gateway::new(json!({})).await;
        gateway.plugin("acl", json!({"allow": ["staff"]}));
        let (status, _, _) = gateway.send("/", &headers).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let group = staff(&gateway.alice);
        gateway.state.store.acl_groups.insert(group.id, group);
        gateway.passes("/", &headers).await;

        let gateway = Gateway::new(json!({})).await;
        gateway.plugin("acl", json!({"deny": ["staff"]}));
        let group = staff(&gateway.alice);
        gateway.state.store.acl_groups.insert(group.id, group);
        let (status, _, _) = gateway.send("/", &headers).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
}

/// A key pair of the moment: `ring` makes it, the credential has its public
/// half as PEM.
#[tokio::test]
async fn eddsa_is_one_of_the_algorithms() {
    use ring::signature::{Ed25519KeyPair, KeyPair};
    let random = ring::rand::SystemRandom::new();
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&random).unwrap();
    let pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
    // RFC 8410: the frame of a SubjectPublicKeyInfo for Ed25519.
    let mut der = vec![
        0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
    ];
    der.extend_from_slice(pair.public_key().as_ref());
    let kind = "PUBLIC KEY";
    let body = STANDARD.encode(der);
    let pem = format!("-----BEGIN {kind}-----\n{body}\n-----END {kind}-----\n");

    let gateway = Gateway::new(json!({})).await;
    gateway.credential(KEY, JwtAlgorithm::EdDSA, None, Some(&pem));
    let signed = encode(
        &Header::new(Algorithm::EdDSA),
        &json!({"iss": KEY}),
        &EncodingKey::from_ed_der(pkcs8.as_ref()),
    )
    .unwrap();
    gateway
        .passes("/", &[("Authorization", &bearer(&signed))])
        .await;
    gateway
        .halts("/", &[("Authorization", &bearer(&token()))])
        .await;
}

#[tokio::test]
async fn a_token_ends_with_the_second_of_exp() {
    let gateway = Gateway::new(json!({})).await;
    let now = Utc::now().timestamp();
    let ends_now = bearer(&sign(&json!({"iss": KEY, "exp": now}), SECRET.as_bytes()));
    gateway.halts("/", &[("Authorization", &ends_now)]).await;
}

/// RFC 7515, section 4.1.11: who does not know what `crit` lists refuses.
#[tokio::test]
async fn a_token_with_critical_extensions_is_refused() {
    let gateway = Gateway::new(json!({})).await;
    let header = Header {
        crit: Some(vec!["exp".into()]),
        ..Header::default()
    };
    let key = EncodingKey::from_secret(SECRET.as_bytes()).unwrap();
    let signed = encode(&header, &json!({"iss": KEY}), &key).unwrap();
    gateway
        .halts("/", &[("Authorization", &bearer(&signed))])
        .await;
}

/// Some servers read `X_Consumer_Username` as `X-Consumer-Username`.
#[tokio::test]
async fn headers_about_the_consumer_do_not_come_with_underscores_either() {
    let gateway = Gateway::new(json!({})).await;
    let headers = [
        ("Authorization", bearer(&token())),
        ("X_Consumer_Username", "someone".into()),
        ("X-Consumer_ID", "someone".into()),
    ];
    let headers = headers
        .each_ref()
        .map(|(name, value)| (*name, value.as_str()));
    let seen = gateway.passes("/", &headers).await;
    assert!(!seen.to_string().contains("someone"), "{seen}");
    assert_eq!(seen["x-consumer-username"], "alice");
}

/// What another plugin or another instance of this one has found stays, when
/// this one is there for `anonymous`.
#[tokio::test]
async fn anonymous_takes_the_place_of_nobody() {
    let gateway = Gateway::new(json!({})).await;
    let guest = Consumer::new(Some("guest".into()), None);
    gateway.state.store.insert_consumer(guest.clone());
    let chain = &gateway.state.plugins;
    let anonymous = (
        "jwt".to_owned(),
        json!({"anonymous": "guest", "header_names": ["x-other"]}),
    );
    let request = |headers: HashMap<String, String>| {
        PluginCtx::new(
            "GET".into(),
            "/".into(),
            headers,
            Default::default(),
            "192.0.2.1".into(),
        )
    };

    // Another plugin has found alice.
    let mut ctx = request(HashMap::new());
    ctx.consumer_id = Some(gateway.alice.id);
    ctx.consumer_username = Some("alice".into());
    assert!(
        chain
            .run_access(&mut ctx, &[anonymous.clone()])
            .await
            .is_none()
    );
    assert_eq!(ctx.consumer_username.as_deref(), Some("alice"));

    // The first instance has.
    let mut ctx = request([("authorization".to_owned(), bearer(&token()))].into());
    let both = [("jwt".to_owned(), json!({})), anonymous.clone()];
    assert!(chain.run_access(&mut ctx, &both).await.is_none());
    assert_eq!(ctx.consumer_username.as_deref(), Some("alice"));

    // Nobody has: the guest is one that a later instance may replace.
    let mut ctx = request([("authorization".to_owned(), bearer(&token()))].into());
    let both = [
        anonymous.clone(),
        ("jwt".to_owned(), json!({"anonymous": "guest"})),
    ];
    assert!(chain.run_access(&mut ctx, &both).await.is_none());
    assert_eq!(ctx.consumer_username.as_deref(), Some("alice"));
    let mut ctx = request(HashMap::new());
    assert!(chain.run_access(&mut ctx, &both).await.is_none());
    assert_eq!(ctx.consumer_username.as_deref(), Some("guest"));
}

/// Settings that are none of this plugin: the admin API does not take them,
/// and where they are all the same nothing passes.
#[tokio::test]
async fn settings_of_the_wrong_shape_are_refused() {
    let gateway = Gateway::new(json!({})).await;
    let authorization = bearer(&token());
    for config in [
        json!({"claims_to_verify": "exp"}),
        json!({"claims_to_verify": ["exp", "tenant"]}),
        json!({"claims_to_verify": [7]}),
        json!({"maximum_expiration": "60"}),
        json!({"maximum_expiration": -1}),
        json!({"maximum_expiration": 31_536_001}),
        json!({"run_on_preflight": "false"}),
        json!({"secret_is_base64": "true"}),
        json!({"key_claim_name": 7}),
        json!({"key_claim_name": ""}),
        json!({"header_names": "authorization"}),
        json!({"anonymous": true}),
        json!({"realm": "a\"b"}),
        json!({"claim_to_verify": ["exp"]}),
        json!([]),
    ] {
        let plugin = json!({"name": "jwt", "config": config});
        let (status, answer) = gateway.admin("POST", "plugins", plugin).await;
        assert_eq!(status, 400, "{config}: {answer}");

        let other = Gateway::new(config).await;
        other.halts("/", &[("Authorization", &authorization)]).await;
    }
    // Nor does a change bring them in.
    let plugin = json!({"name": "jwt", "config": {"claims_to_verify": ["exp"], "realm": null}});
    let (status, made) = gateway.admin("POST", "plugins", plugin).await;
    assert_eq!(status, 201, "{made}");
    let path = format!("plugins/{}", made["id"].as_str().unwrap());
    let change = json!({"name": "jwt", "config": {"claims_to_verify": "exp"}});
    assert_eq!(gateway.admin("PATCH", &path, change).await.0, 400);
    let (_, kept) = gateway.admin("GET", &path, json!(null)).await;
    assert_eq!(kept["config"]["claims_to_verify"], json!(["exp"]));
}

#[tokio::test]
async fn a_key_belongs_to_one_credential() {
    let gateway = Gateway::new(json!({})).await;
    let bob = Consumer::new(Some("bob".into()), None);
    gateway.state.store.insert_consumer(bob);
    let mine = json!({"key": "one", "secret": SECRET});
    let (status, first) = gateway
        .admin("POST", "consumers/alice/jwt", mine.clone())
        .await;
    assert_eq!(status, 201);
    let taken = json!({"key": "one", "secret": "of bob"});
    let (status, answer) = gateway.admin("POST", "consumers/bob/jwt", taken).await;
    assert_eq!(status, 409, "{answer}");
    let signed = bearer(&sign(&json!({"iss": "one"}), SECRET.as_bytes()));
    let seen = gateway.passes("/", &[("Authorization", &signed)]).await;
    assert_eq!(seen["x-consumer-username"], "alice");

    // When it is deleted the key is free, and so it is without its consumer.
    let path = format!("consumers/alice/jwt/{}", first["id"].as_str().unwrap());
    assert_eq!(gateway.admin("DELETE", &path, json!(null)).await.0, 204);
    gateway.halts("/", &[("Authorization", &signed)]).await;
    assert_eq!(
        gateway
            .admin("POST", "consumers/bob/jwt", mine.clone())
            .await
            .0,
        201
    );
    assert_eq!(
        gateway
            .admin("DELETE", "consumers/bob", json!(null))
            .await
            .0,
        204
    );
    assert_eq!(
        gateway.admin("POST", "consumers/alice/jwt", mine).await.0,
        201
    );
}

/// Deleting a credential takes no other one away.
#[tokio::test]
async fn deleting_a_credential_leaves_the_one_that_has_its_key() {
    let gateway = Gateway::new(json!({})).await;
    let store = &gateway.state.store;
    let old = *store.jwt_key_idx.get(KEY).unwrap();
    gateway.credential(KEY, JwtAlgorithm::HS256, Some(SECRET), None);
    let path = format!("consumers/alice/jwt/{old}");
    assert_eq!(gateway.admin("DELETE", &path, json!(null)).await.0, 204);
    let authorization = bearer(&token());
    gateway
        .passes("/", &[("Authorization", &authorization)])
        .await;
}

#[tokio::test]
async fn a_credential_that_can_check_nothing_is_not_made() {
    let gateway = Gateway::new(json!({})).await;
    for credential in [
        json!({"algorithm": "RS256"}),
        json!({"algorithm": "ES256", "rsa_public_key": "not a key"}),
        json!({"algorithm": "HS256", "secret": ""}),
        json!({"key": ""}),
    ] {
        let (status, answer) = gateway
            .admin("POST", "consumers/alice/jwt", credential.clone())
            .await;
        assert_eq!(status, 400, "{credential}: {answer}");
    }
    let (status, made) = gateway
        .admin("POST", "consumers/alice/jwt", json!({}))
        .await;
    assert_eq!(status, 201);
    assert!(made["secret"].as_str().unwrap().len() >= 32);
}
