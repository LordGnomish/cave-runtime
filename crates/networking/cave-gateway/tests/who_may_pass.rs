// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The plugins that decide who gets through to a service: `key-auth`,
//! `basic-auth`, `hmac-auth`, `oauth2`, `acl` and `ip-restriction`. What they
//! are shown is compared with the credentials in the store, and a plugin or a
//! setting that the gateway does not know lets nobody through.

use axum::extract::Request;
use axum::{Json, Router};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use cave_gateway::models::{Consumer, OAuth2Credential, Plugin, Protocol, Route, Service};
use cave_gateway::store::OAuth2Token;
use cave_gateway::{GatewayState, admin_router, proxy_router};
use chrono::{Duration, Utc};
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::Arc;
use uuid::Uuid;

/// Not a secret of anything but these tests.
const WORDS: &str = "words that only this test knows";

/// A gateway with one route, whose service answers with the headers it got.
struct Gateway {
    address: SocketAddr,
    admin: SocketAddr,
    state: Arc<GatewayState>,
}

async fn listen(app: Router) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = app.into_make_service_with_connect_info::<SocketAddr>();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    address
}

impl Gateway {
    /// With the consumers `alice` and `guest`.
    async fn new() -> Self {
        let service = listen(Router::new().fallback(async |request: Request| {
            let headers = request.headers().iter();
            let headers: serde_json::Map<String, Value> = headers
                .map(|(name, value)| (name.to_string(), value.to_str().unwrap().into()))
                .collect();
            let body = axum::body::to_bytes(request.into_body(), 1024).await;
            let body = String::from_utf8(body.unwrap().to_vec()).unwrap();
            Json(json!({"headers": headers, "body": body}))
        }))
        .await;
        let state = GatewayState::new();
        let mut echo = Service::new("127.0.0.1".into(), service.port(), Protocol::Http);
        echo.name = Some("echo".into());
        let mut route = Route::new(echo.id);
        route.paths = Some(vec!["/".into()]);
        state.store.insert_service(echo);
        state.store.insert_route(route);
        for name in ["alice", "guest"] {
            let consumer = Consumer::new(Some(name.into()), None);
            state.store.insert_consumer(consumer);
        }
        Self {
            address: listen(proxy_router(state.clone())).await,
            admin: listen(admin_router(state.clone())).await,
            state,
        }
    }

    async fn with(name: &str, config: Value) -> Self {
        let gateway = Self::new().await;
        gateway.plugin(name, config).await;
        gateway
    }

    async fn plugin(&self, name: &str, config: Value) {
        let body = json!({"name": name, "config": config});
        let (status, answer) = self.admin("POST", "plugins", body).await;
        assert_eq!(status, 201, "{answer}");
    }

    /// Puts a plugin in the store without asking the admin API.
    fn stored(&self, name: &str, config: Value) {
        let plugin = Plugin::new(name.into(), config);
        self.state.store.insert_plugin(plugin);
    }

    fn without_plugins(&self) {
        self.state.store.plugins.clear();
    }

    async fn admin(&self, method: &str, path: &str, body: Value) -> (u16, Value) {
        let url = format!("http://{}/admin/v1/{path}", self.admin);
        let method = method.parse().unwrap();
        let request = reqwest::Client::new().request(method, url).json(&body);
        let answer = request.send().await.unwrap();
        let status = answer.status().as_u16();
        (status, answer.json().await.unwrap_or_default())
    }

    async fn credential(&self, kind: &str, body: Value) -> Value {
        let path = format!("consumers/alice/{kind}");
        let (status, answer) = self.admin("POST", &path, body).await;
        assert_eq!(status, 201, "{answer}");
        answer
    }

    fn consumer(&self, name: &str) -> Consumer {
        self.state.store.get_consumer_by_id_or_name(name).unwrap()
    }

    async fn send(
        &self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> (u16, Value) {
        let url = format!("http://{}{path}", self.address);
        let method = method.parse().unwrap();
        let mut request = reqwest::Client::new().request(method, url);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let answer = request.body(body.to_owned()).send().await.unwrap();
        let status = answer.status().as_u16();
        (status, answer.json().await.unwrap_or_default())
    }

    async fn get(&self, path: &str, headers: &[(&str, &str)]) -> (u16, Value) {
        self.send("GET", path, headers, "").await
    }

    /// Who the service was told the request is from. None: it got nothing.
    async fn who(&self, path: &str, headers: &[(&str, &str)]) -> Option<String> {
        let (status, seen) = self.get(path, headers).await;
        match status {
            200 => {
                let name = seen["headers"]["x-consumer-username"].as_str();
                Some(name.unwrap_or("nobody").to_owned())
            }
            401 | 403 => None,
            other => panic!("{other}: {seen}"),
        }
    }
}

fn basic(user: &str, password: &str) -> String {
    format!("Basic {}", STANDARD.encode(format!("{user}:{password}")))
}

// ── Names and settings ───────────────────────────────────────────────────────

#[tokio::test]
async fn a_plugin_that_does_not_exist_is_refused() {
    let gateway = Gateway::new().await;
    for name in ["key_auth", "Key-Auth", "no-such-plugin", ""] {
        let (status, answer) = gateway
            .admin("POST", "plugins", json!({"name": name}))
            .await;
        assert_eq!(status, 400, "{name}");
        let message = answer["message"].as_str().unwrap();
        assert!(message.contains(&format!("`{name}`")), "{message}");
        assert!(gateway.state.store.plugins.is_empty());
    }
    // Every plugin that the gateway says it has is one it has.
    let (_, known) = gateway.admin("GET", "plugins/enabled", json!({})).await;
    let known = known["enabled_plugins"].as_array().unwrap();
    assert!(known.len() >= 20);
    for name in known {
        assert!(gateway.state.plugins.get(name.as_str().unwrap()).is_some());
    }
}

#[tokio::test]
async fn a_stored_plugin_that_does_not_exist_lets_nobody_through() {
    let gateway = Gateway::new().await;
    assert_eq!(gateway.get("/", &[]).await.0, 200);
    gateway.stored("no-such-plugin", json!({}));
    let (status, answer) = gateway.get("/", &[]).await;
    assert_eq!(status, 500);
    assert!(!answer.to_string().contains("no-such-plugin"));
    // One that is switched off is not asked.
    for mut plugin in gateway.state.store.plugins.iter_mut() {
        plugin.enabled = false;
    }
    assert_eq!(gateway.get("/", &[]).await.0, 200);
}

const UNREADABLE: [(&str, &str); 38] = [
    ("key-auth", r#"[]"#),
    ("key-auth", r#"{"key_names": "apikey"}"#),
    ("key-auth", r#"{"key_names": []}"#),
    ("key-auth", r#"{"key_in_headers": true}"#),
    ("key-auth", r#"{"key_in_header": "no"}"#),
    (
        "key-auth",
        r#"{"key_in_header": false, "key_in_query": false}"#,
    ),
    ("key-auth", r#"{"anonymous": true}"#),
    ("basic-auth", r#"{"anonymos": "guest"}"#),
    ("basic-auth", r#"{"hide_credentials": 1}"#),
    ("basic-auth", r#"{"realm": "a\"b"}"#),
    ("hmac-auth", r#"{"clock_skew": 0}"#),
    ("hmac-auth", r#"{"clock_skew": "300"}"#),
    ("hmac-auth", r#"{"algorithms": ["hmac-md5"]}"#),
    ("hmac-auth", r#"{"algorithms": []}"#),
    ("hmac-auth", r#"{"enforce_header": ["date"]}"#),
    ("hmac-auth", r#"{"validate_request_body": "true"}"#),
    ("oauth2", r#"{"global_credential": true}"#),
    ("oauth2", r#"{"auth_header_name": ""}"#),
    ("oauth2", r#"{"pkce": "off"}"#),
    ("oauth2", r#"{"mandatory_scope": true}"#),
    ("acl", r#"{}"#),
    ("acl", r#"{"allow": []}"#),
    ("acl", r#"{"deny": []}"#),
    ("acl", r#"{"allow": "admin"}"#),
    ("acl", r#"{"allow": [1]}"#),
    ("acl", r#"{"allow": ["a"], "deny": ["b"]}"#),
    ("acl", r#"{"whitelist": ["admin"]}"#),
    (
        "acl",
        r#"{"allow": ["a"], "always_use_authenticated_groups": true}"#,
    ),
    ("ip-restriction", r#"{}"#),
    ("ip-restriction", r#"{"allow": []}"#),
    ("ip-restriction", r#"{"allow": "127.0.0.1"}"#),
    ("ip-restriction", r#"{"allow": ["127.0.0.1/33"]}"#),
    ("ip-restriction", r#"{"deny": ["example.com"]}"#),
    ("ip-restriction", r#"{"deny": [7]}"#),
    ("ip-restriction", r#"{"blacklist": ["127.0.0.1"]}"#),
    (
        "ip-restriction",
        r#"{"allow": ["127.0.0.1"], "status": 200}"#,
    ),
    (
        "ip-restriction",
        r#"{"allow": ["127.0.0.1"], "status": 7000}"#,
    ),
    (
        "ip-restriction",
        r#"{"allow": ["127.0.0.1"], "message": 1}"#,
    ),
];

#[tokio::test]
async fn settings_that_cannot_be_read_are_refused_and_let_nobody_through() {
    let gateway = Gateway::new().await;
    gateway
        .credential("key-auth", json!({"key": "alices-key"}))
        .await;
    gateway
        .credential("basic-auth", json!({"username": "al", "password": WORDS}))
        .await;
    let (_, made) = gateway
        .admin(
            "POST",
            "plugins",
            json!({"name": "ip-restriction", "config": {"allow": ["127.0.0.1"]}}),
        )
        .await;
    let good = format!("plugins/{}", made["id"].as_str().unwrap());
    for (name, config) in UNREADABLE {
        let config: Value = serde_json::from_str(config).unwrap();
        let body = json!({"name": name, "config": config});
        let (status, answer) = gateway.admin("POST", "plugins", body.clone()).await;
        assert_eq!(status, 400, "{name} {config}: {answer}");
        if name == "ip-restriction" {
            let (status, _) = gateway.admin("PATCH", &good, body).await;
            assert_eq!(status, 400, "{config}");
        }
    }
    for (name, config) in UNREADABLE {
        gateway.without_plugins();
        let config: Value = serde_json::from_str(config).unwrap();
        gateway.stored(name, config.clone());
        let headers = [
            ("apikey", "alices-key"),
            ("authorization", &basic("al", WORDS)),
        ];
        let (status, answer) = gateway.get("/", &headers).await;
        assert_eq!(status, 500, "{name} {config}: {answer}");
    }
}

#[tokio::test]
async fn a_plugin_is_bound_to_a_service_or_route_that_exists() {
    let gateway = Gateway::new().await;
    for scope in [
        json!({"service": {"id": Uuid::new_v4()}}),
        json!({"service": {"name": "no-such-service"}}),
        json!({"route": {"id": Uuid::new_v4()}}),
        json!({"service": {}}),
        json!({"consumer": {"id": gateway.consumer("alice").id}}),
    ] {
        let mut body = scope.clone();
        body["name"] = json!("key-auth");
        let (status, _) = gateway.admin("POST", "plugins", body).await;
        assert_eq!(status, 400, "{scope}");
    }
    let body = json!({"name": "key-auth", "service": {"name": "echo"}});
    let (status, made) = gateway.admin("POST", "plugins", body).await;
    assert_eq!(status, 201);
    assert!(made["service_id"].is_string());
    assert_eq!(gateway.who("/", &[]).await, None);
}

// ── key-auth ─────────────────────────────────────────────────────────────────

#[tokio::test]
async fn key_auth_wants_the_key_of_a_consumer() {
    let gateway = Gateway::with("key-auth", json!({})).await;
    let made = gateway
        .credential("key-auth", json!({"key": "alices-key"}))
        .await;
    let alice = Some("alice".to_owned());
    assert_eq!(gateway.who("/", &[("apikey", "alices-key")]).await, alice);
    assert_eq!(gateway.who("/?apikey=alices-key", &[]).await, alice);
    assert_eq!(gateway.who("/?apikey=alices%2Dkey", &[]).await, alice);

    assert_eq!(gateway.who("/", &[]).await, None);
    for bad in ["alices-ke", "alices-key2", "", "Alices-Key"] {
        assert_eq!(gateway.who("/", &[("apikey", bad)]).await, None, "{bad}");
    }
    let two = gateway.who("/?apikey=alices-key", &[("apikey", "other")]);
    assert_eq!(two.await, None);
    assert_eq!(gateway.who("/?apikey=alices-key&apikey=b", &[]).await, None);

    let path = format!("consumers/alice/key-auth/{}", made["id"].as_str().unwrap());
    let (status, _) = gateway.admin("DELETE", &path, json!({})).await;
    assert_eq!(status, 204);
    assert_eq!(gateway.who("/", &[("apikey", "alices-key")]).await, None);
}

#[tokio::test]
async fn a_key_has_one_owner_and_an_end() {
    let gateway = Gateway::with("key-auth", json!({})).await;
    let key = json!({"key": "alices-key", "ttl": 60});
    gateway.credential("key-auth", key.clone()).await;
    let (status, _) = gateway.admin("POST", "consumers/guest/key-auth", key).await;
    assert_eq!(status, 409);
    let empty = json!({"key": ""});
    let (status, _) = gateway
        .admin("POST", "consumers/guest/key-auth", empty)
        .await;
    assert_eq!(status, 400);

    let header = [("apikey", "alices-key")];
    assert_eq!(gateway.who("/", &header).await.as_deref(), Some("alice"));
    for mut credential in gateway.state.store.key_auth.iter_mut() {
        credential.created_at = Utc::now() - Duration::seconds(61);
    }
    assert_eq!(gateway.who("/", &header).await, None);
}

#[tokio::test]
async fn a_key_with_no_time_has_no_end() {
    let gateway = Gateway::with("key-auth", json!({})).await;
    let key = json!({"key": "alices-key", "ttl": 0});
    gateway.credential("key-auth", key).await;
    let header = [("apikey", "alices-key")];
    assert_eq!(gateway.who("/", &header).await.as_deref(), Some("alice"));
    for mut credential in gateway.state.store.key_auth.iter_mut() {
        credential.created_at = Utc::now() - Duration::days(1000);
    }
    assert_eq!(gateway.who("/", &header).await.as_deref(), Some("alice"));
}

#[tokio::test]
async fn key_auth_takes_its_settings() {
    let gateway = Gateway::new().await;
    gateway
        .credential("key-auth", json!({"key": "alices-key"}))
        .await;
    let config = json!({"key_names": ["X-Key"], "hide_credentials": true, "key_in_body": true});
    gateway.plugin("key-auth", config).await;
    let (status, seen) = gateway.get("/", &[("x-key", "alices-key")]).await;
    assert_eq!(status, 200);
    assert_eq!(seen["headers"]["x-key"], Value::Null);
    assert_eq!(gateway.who("/", &[("apikey", "alices-key")]).await, None);

    let form = [("content-type", "application/x-www-form-urlencoded")];
    let body = "X-Key=alices-key&a=1+2";
    let (status, seen) = gateway.send("POST", "/", &form, body).await;
    assert_eq!((status, &seen["body"]), (200, &json!("a=1+2")));
    let text = [("content-type", "application/json")];
    let body = r#"{"X-Key":"alices-key","a":1}"#;
    let (status, seen) = gateway.send("POST", "/", &text, body).await;
    assert_eq!((status, &seen["body"]), (200, &json!(r#"{"a":1}"#)));
    assert_eq!(gateway.send("POST", "/", &text, "[").await.0, 401);

    gateway.without_plugins();
    let config = json!({"key_in_query": false, "run_on_preflight": false});
    gateway.plugin("key-auth", config).await;
    assert_eq!(gateway.who("/?apikey=alices-key", &[]).await, None);
    assert_eq!(gateway.send("OPTIONS", "/", &[], "").await.0, 200);
}

// ── basic-auth ───────────────────────────────────────────────────────────────

#[tokio::test]
async fn basic_auth_wants_the_password_of_a_consumer() {
    let gateway = Gateway::with("basic-auth", json!({})).await;
    let user = json!({"username": "al", "password": "a:b"});
    let made = gateway.credential("basic-auth", user.clone()).await;
    assert!(!made.to_string().contains("a:b"), "{made}");
    for stored in gateway.state.store.basic_auth.iter() {
        assert_ne!(stored.password, "a:b");
    }
    let good = basic("al", "a:b");
    let who = gateway.who("/", &[("authorization", &good)]).await;
    assert_eq!(who.as_deref(), Some("alice"));
    let lower = good.replace("Basic", "basic");
    let who = gateway.who("/", &[("authorization", &lower)]).await;
    assert_eq!(who.as_deref(), Some("alice"));

    for bad in [
        basic("al", "a"),
        basic("al", ""),
        basic("bo", "a:b"),
        basic("", ""),
        good.replace("Basic", "Bearer"),
        "Basic".into(),
        "Basic !".into(),
    ] {
        let who = gateway.who("/", &[("authorization", &bad)]).await;
        assert_eq!(who, None, "{bad}");
    }
    assert_eq!(gateway.who("/", &[]).await, None);
    let (status, _) = gateway
        .admin("POST", "consumers/guest/basic-auth", user)
        .await;
    assert_eq!(status, 409);
}

// ── hmac-auth ────────────────────────────────────────────────────────────────

/// The `Authorization` header for a text that was signed.
fn signed(user: &str, headers: &str, text: &str) -> String {
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, WORDS.as_bytes());
    let signature = STANDARD.encode(ring::hmac::sign(&key, text.as_bytes()));
    format!(
        r#"hmac username="{user}", algorithm="hmac-sha256", headers="{headers}", signature="{signature}""#
    )
}

fn date(offset: i64) -> String {
    let time = Utc::now() + Duration::seconds(offset);
    time.format("%a, %d %b %Y %H:%M:%S GMT").to_string()
}

#[tokio::test]
async fn hmac_auth_wants_a_signature_with_the_secret_of_a_consumer() {
    let gateway = Gateway::with("hmac-auth", json!({})).await;
    let user = json!({"username": "al", "secret": WORDS});
    gateway.credential("hmac-auth", user).await;
    let now = date(0);
    let good = signed("al", "date", &format!("date: {now}"));
    let headers = [("date", now.as_str()), ("authorization", &good)];
    let who = gateway.who("/", &headers);
    assert_eq!(who.await.as_deref(), Some("alice"));

    // Another time, another user, another secret, another algorithm, no header.
    // (A minute, not a second: the clock may have gone on since `now`.)
    let earlier = date(-60);
    for (date, header) in [
        (&earlier, good.clone()),
        (&now, good.replace("al", "bo")),
        (&now, signed("al", "date", "date: x")),
        (&now, good.replace("sha256", "sha512")),
        (&now, good.replace("sha256", "sha1")),
        (&now, good.replace("hmac username", "username")),
        (&now, "hmac".into()),
    ] {
        let headers = [("date", date.as_str()), ("authorization", &header)];
        assert_eq!(gateway.who("/", &headers).await, None, "{header}");
    }
    assert_eq!(gateway.who("/", &[("date", &now)]).await, None);
}

#[tokio::test]
async fn hmac_auth_wants_a_signed_date_that_is_near() {
    let gateway = Gateway::with("hmac-auth", json!({"clock_skew": 100})).await;
    let user = json!({"username": "al", "secret": WORDS});
    gateway.credential("hmac-auth", user).await;
    for (name, offset, passes) in [
        ("date", -90, true),
        ("x-date", 90, true),
        ("date", -110, false),
        ("x-date", 110, false),
    ] {
        let time = date(offset);
        let header = signed("al", name, &format!("{name}: {time}"));
        let headers = [(name, time.as_str()), ("authorization", &header)];
        let who = gateway.who("/", &headers).await;
        assert_eq!(who.is_some(), passes, "{name} {offset}");
    }
    // The signature is good, and the time is not part of what was signed.
    let (now, header) = (date(0), signed("al", "host", "host: a.example.com"));
    let headers = [
        ("date", now.as_str()),
        ("host", "a.example.com"),
        ("authorization", &header),
    ];
    assert_eq!(gateway.who("/", &headers).await, None);
}

#[tokio::test]
async fn hmac_auth_takes_its_settings() {
    let gateway = Gateway::new().await;
    let user = json!({"username": "al", "secret": WORDS});
    gateway.credential("hmac-auth", user).await;
    let config = json!({
        "enforce_headers": ["date", "@request-target"],
        "validate_request_body": true,
        "algorithms": ["hmac-sha256"],
        "hide_credentials": true,
    });
    gateway.plugin("hmac-auth", config).await;
    let now = date(0);
    let digest = |body: &str| {
        let digest = ring::digest::digest(&ring::digest::SHA256, body.as_bytes());
        format!("SHA-256={}", STANDARD.encode(digest))
    };
    let target = "@request-target: post /a?b=c";
    let named = "date @request-target digest";
    for (names, body, sent, passes) in [
        (named, "text", "text", true),
        (named, "text", "other", false),
        ("date digest", "text", "text", false),
        ("date @request-target", "text", "text", false),
    ] {
        let digest = digest(body);
        let lines: Vec<String> = names
            .split(' ')
            .map(|name| match name {
                "date" => format!("date: {now}"),
                "digest" => format!("digest: {digest}"),
                _ => target.to_owned(),
            })
            .collect();
        let header = signed("al", names, &lines.join("\n"));
        let headers = [
            ("date", now.as_str()),
            ("digest", &digest),
            ("authorization", &header),
        ];
        let (status, seen) = gateway.send("POST", "/a?b=c", &headers, sent).await;
        assert_eq!(status, if passes { 200 } else { 401 }, "{names} {sent}");
        if passes {
            assert_eq!(seen["headers"]["authorization"], Value::Null);
        }
        let elsewhere = gateway.send("POST", "/a?b=d", &headers, sent).await;
        assert_eq!(elsewhere.0, 401, "{names} {sent}");
    }
    // The first line of the request, as Kong writes it.
    gateway.without_plugins();
    gateway.plugin("hmac-auth", json!({})).await;
    let text = format!("date: {now}\nGET /a?b=c HTTP/1.1");
    let header = signed("al", "date request-line", &text);
    let headers = [("date", now.as_str()), ("authorization", &header)];
    assert_eq!(gateway.get("/a?b=c", &headers).await.0, 200);
    assert_eq!(gateway.get("/a?b=d", &headers).await.0, 401);
}

// ── oauth2 ───────────────────────────────────────────────────────────────────

#[tokio::test]
async fn oauth2_wants_a_token_that_is_in_the_store() {
    let gateway = Gateway::with("oauth2", json!({"global_credentials": true})).await;
    let store = &gateway.state.store;
    let alice = gateway.consumer("alice").id;
    let application = OAuth2Credential {
        id: Uuid::new_v4(),
        consumer_id: alice,
        name: "app".into(),
        client_id: "app-1".into(),
        client_secret: String::new(),
        redirect_uris: Vec::new(),
        tags: Vec::new(),
        created_at: Utc::now(),
    };
    store
        .oauth2_client_idx
        .insert("app-1".into(), application.id);
    store.oauth2_creds.insert(application.id, application);
    let token = |name: &str, client: &str, age: i64, expires_in: u64| {
        let token = OAuth2Token {
            access_token: name.into(),
            token_type: "bearer".into(),
            expires_in,
            consumer_id: alice,
            client_id: client.into(),
            scope: Some("read".into()),
            created_at: Utc::now() - Duration::seconds(age),
        };
        store.oauth2_tokens.insert(name.into(), token);
    };
    token("good", "app-1", 10, 7200);
    token("forever", "app-1", 100_000, 0);
    token("old", "app-1", 7201, 7200);
    token("orphan", "app-2", 10, 7200);

    for (header, passes) in [
        ("Bearer good", true),
        ("bearer good", true),
        ("Bearer forever", true),
        ("Bearer old", false),
        ("Bearer orphan", false),
        ("Bearer other", false),
        ("Bearer", false),
        ("Basic good", false),
    ] {
        let who = gateway.who("/", &[("authorization", header)]).await;
        assert_eq!(who.is_some(), passes, "{header}");
    }
    let (_, seen) = gateway
        .get("/?access_token=good", &[("x-authenticated-scope", "all")])
        .await;
    assert_eq!(seen["headers"]["x-consumer-username"], "alice");
    assert_eq!(seen["headers"]["x-authenticated-scope"], "read");
    assert_eq!(gateway.who("/?access_token=other", &[]).await, None);
    assert_eq!(gateway.who("/", &[]).await, None);

    // Such a token is not for one service, so the setting has to allow it.
    gateway.without_plugins();
    gateway.plugin("oauth2", json!({})).await;
    let header = [("authorization", "Bearer good")];
    assert_eq!(gateway.who("/", &header).await, None);
}

// ── anonymous, and what the service is told ──────────────────────────────────

#[tokio::test]
async fn the_service_hears_about_the_consumer_from_the_gateway_alone() {
    for name in ["key-auth", "basic-auth", "hmac-auth", "oauth2"] {
        let gateway = Gateway::with(name, json!({"anonymous": "guest"})).await;
        gateway
            .credential("key-auth", json!({"key": "alices-key"}))
            .await;
        let said = [
            ("x-consumer-username", "alice"),
            ("x_consumer_username", "alice"),
            ("x-consumer-groups", "admin"),
            ("x-credential-identifier", "one"),
        ];
        let (status, seen) = gateway.get("/", &said).await;
        assert_eq!(status, 200, "{name}");
        let seen = &seen["headers"];
        assert_eq!(seen["x-consumer-username"], "guest", "{name}");
        assert_eq!(seen["x-anonymous-consumer"], "true", "{name}");
        for header in [
            "x_consumer_username",
            "x-consumer-groups",
            "x-credential-identifier",
        ] {
            assert_eq!(seen[header], Value::Null, "{name} {header}");
        }
        gateway.without_plugins();
        let nobody = json!({"anonymous": "no-such-consumer"});
        gateway.plugin(name, nobody).await;
        assert_eq!(gateway.who("/", &[]).await, None, "{name}");
    }
}

#[tokio::test]
async fn one_of_several_ways_to_say_who_one_is_can_be_enough() {
    let gateway = Gateway::new().await;
    for (kind, credential) in [
        ("key-auth", json!({"key": "alices-key"})),
        ("basic-auth", json!({"username": "al", "password": WORDS})),
    ] {
        gateway.credential(kind, credential).await;
        gateway.plugin(kind, json!({"anonymous": "guest"})).await;
    }
    let password = basic("al", WORDS);
    for (headers, who) in [
        (vec![("apikey", "alices-key")], "alice"),
        (vec![("authorization", password.as_str())], "alice"),
        (vec![("apikey", "x")], "guest"),
        (vec![], "guest"),
    ] {
        assert_eq!(gateway.who("/", &headers).await.as_deref(), Some(who));
    }
    // Without `anonymous` each of them is asked for.
    gateway.without_plugins();
    gateway.plugin("key-auth", json!({})).await;
    gateway.plugin("basic-auth", json!({})).await;
    assert_eq!(gateway.who("/", &[("apikey", "alices-key")]).await, None);
}

// ── acl ──────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn acl_asks_for_the_groups_of_the_consumer_in_the_store() {
    let gateway = Gateway::new().await;
    for name in ["alice", "guest"] {
        let path = format!("consumers/{name}/key-auth");
        let key = json!({"key": format!("key-of-{name}")});
        assert_eq!(gateway.admin("POST", &path, key).await.0, 201);
    }
    gateway.credential("acls", json!({"group": "staff"})).await;
    let (alice, guest) = ([("apikey", "key-of-alice")], [("apikey", "key-of-guest")]);
    for (config, alice_passes, guest_passes) in [
        (json!({"allow": ["staff"]}), true, false),
        (json!({"allow": ["other"]}), false, false),
        (json!({"deny": ["staff"]}), false, true),
    ] {
        gateway.without_plugins();
        gateway.plugin("key-auth", json!({})).await;
        gateway.plugin("acl", config.clone()).await;
        let who = gateway.who("/", &alice).await;
        assert_eq!(who.is_some(), alice_passes, "{config}");
        let who = gateway.who("/", &guest).await;
        assert_eq!(who.is_some(), guest_passes, "{config}");
        // Nobody is not a consumer that is in no group.
        gateway.without_plugins();
        gateway.plugin("acl", config.clone()).await;
        assert_eq!(gateway.get("/", &alice).await.0, 401, "{config}");
    }
}

#[tokio::test]
async fn acl_tells_the_service_the_groups_unless_it_is_not_to() {
    let gateway = Gateway::new().await;
    gateway
        .credential("key-auth", json!({"key": "alices-key"}))
        .await;
    gateway.credential("acls", json!({"group": "staff"})).await;
    for (hidden, expected) in [(false, json!("staff")), (true, Value::Null)] {
        gateway.without_plugins();
        gateway.plugin("key-auth", json!({})).await;
        let config = json!({"allow": ["staff"], "hide_groups_header": hidden});
        gateway.plugin("acl", config).await;
        let headers = [("apikey", "alices-key"), ("x-consumer-groups", "admin")];
        let (_, seen) = gateway.get("/", &headers).await;
        assert_eq!(seen["headers"]["x-consumer-groups"], expected);
    }
}

// ── ip-restriction ───────────────────────────────────────────────────────────

#[tokio::test]
async fn ip_restriction_looks_at_the_address_of_the_connection() {
    let gateway = Gateway::new().await;
    for (config, passes) in [
        (json!({"allow": ["127.0.0.0/8"]}), true),
        (json!({"allow": ["192.0.2.1"]}), false),
        (json!({"deny": ["127.0.0.1"]}), false),
        (json!({"deny": ["192.0.2.0/24"]}), true),
        (
            json!({"allow": ["127.0.0.1"], "deny": ["127.0.0.0/8"]}),
            false,
        ),
    ] {
        gateway.without_plugins();
        gateway.plugin("ip-restriction", config.clone()).await;
        for said in ["192.0.2.1", "127.0.0.1", "198.51.100.1, 192.0.2.1"] {
            let headers = [("x-forwarded-for", said), ("x-real-ip", said)];
            let (status, _) = gateway.get("/", &headers).await;
            let expected = if passes { 200 } else { 403 };
            assert_eq!(status, expected, "{config} {said}");
        }
    }
    gateway.without_plugins();
    let config = json!({"allow": ["192.0.2.1"], "status": 404, "message": "nothing here"});
    gateway.plugin("ip-restriction", config).await;
    let answer = gateway.get("/", &[]).await;
    assert_eq!(answer, (404, json!({"message": "nothing here"})));
}

#[tokio::test]
async fn the_credentials_of_a_consumer_go_with_it() {
    let gateway = Gateway::new().await;
    for (kind, credential) in [
        ("key-auth", json!({"key": "alices-key"})),
        ("basic-auth", json!({"username": "al", "password": WORDS})),
        ("hmac-auth", json!({"username": "al", "secret": WORDS})),
        ("acls", json!({"group": "staff"})),
    ] {
        gateway.credential(kind, credential).await;
    }
    let (status, _) = gateway.admin("DELETE", "consumers/alice", json!({})).await;
    assert_eq!(status, 204);
    let store = &gateway.state.store;
    assert!(store.key_auth.is_empty() && store.key_auth_idx.is_empty());
    assert!(store.basic_auth.is_empty() && store.basic_auth_idx.is_empty());
    assert!(store.hmac_auth.is_empty() && store.hmac_auth_idx.is_empty());
    assert!(store.acl_groups.is_empty());
}

#[tokio::test]
async fn what_is_left_of_a_path_stays_a_path() {
    let gateway = Gateway::new().await;
    for path in ["/", "/a", "/a/b", "/@a.example.com/", "/:1/"] {
        assert_eq!(gateway.get(path, &[]).await.0, 200, "{path}");
    }
}
