// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The routes of the vault as a client sees them: a token is checked before a
//! handler runs, its policies decide what it may do, and what somebody has
//! put in to be kept is not in the answers about it.

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Method, Request};
use cave_vault::VaultState;
use cave_vault::core::Policy;
use cave_vault::token::CreateTokenParams;
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::Arc;
use tower::ServiceExt;

struct Vault {
    state: Arc<VaultState>,
    app: Router,
    root: String,
}

impl Vault {
    /// An initialised, open vault.
    async fn open() -> Self {
        let state = VaultState::new();
        let app = cave_vault::router(state.clone());
        let mut vault = Vault {
            state,
            app,
            root: String::new(),
        };
        let shares = json!({"secret_shares": 3, "secret_threshold": 2});
        let (status, made) = vault.ask("POST", "sys/init", "", shares).await;
        assert_eq!(status, 200);
        vault.root = made["data"]["root_token"].as_str().unwrap().to_owned();
        for share in made["data"]["keys"].as_array().unwrap().iter().take(2) {
            let status = vault.status("POST", "sys/unseal", "", json!({"key": share}));
            assert_eq!(status.await, 200);
        }
        vault
    }

    async fn ask_from(
        &self,
        from: Option<&str>,
        method: &str,
        path: &str,
        token: &str,
        body: Value,
    ) -> (u16, Value) {
        let mut request = Request::builder()
            .method(Method::from_bytes(method.as_bytes()).unwrap())
            .uri(format!("/v1/{path}"))
            .header("content-type", "application/json");
        if !token.is_empty() {
            request = request.header("x-vault-token", token);
        }
        if let Some(from) = from {
            let address: SocketAddr = from.parse().unwrap();
            request = request.extension(ConnectInfo(address));
        }
        let request = request.body(Body::from(body.to_string())).unwrap();
        let answer = self.app.clone().oneshot(request).await.unwrap();
        let status = answer.status().as_u16();
        let bytes = axum::body::to_bytes(answer.into_body(), usize::MAX)
            .await
            .unwrap();
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, body)
    }

    async fn ask(&self, method: &str, path: &str, token: &str, body: Value) -> (u16, Value) {
        self.ask_from(None, method, path, token, body).await
    }

    async fn status(&self, method: &str, path: &str, token: &str, body: Value) -> u16 {
        self.ask(method, path, token, body).await.0
    }

    /// A token whose only policy is `hcl`.
    async fn with_policy(&self, name: &str, hcl: &str) -> String {
        let policy = Policy::parse(name, hcl).unwrap();
        self.state.policy_store.write().await.put(policy);
        self.with_policies(&[name]).await
    }

    async fn with_policies(&self, names: &[&str]) -> String {
        self.token(CreateTokenParams {
            policies: Some(names.iter().map(|name| (*name).to_owned()).collect()),
            no_default_policy: Some(true),
            ..Default::default()
        })
        .await
    }

    async fn token(&self, params: CreateTokenParams) -> String {
        let mut tokens = self.state.token_store.write().await;
        tokens.create(&params, None).unwrap().id
    }
}

/// The routes of the vault, from the list of all routes of the server.
fn routes() -> Vec<(String, String)> {
    let list = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../ops/cave-runtime/tests/fixtures/routes.txt"
    );
    let mounts = [
        "auth",
        "aws",
        "cubbyhole",
        "database",
        "identity",
        "kv",
        "pki",
        "secret",
        "ssh",
        "sys",
        "totp",
        "transit",
    ];
    let list = std::fs::read_to_string(list).unwrap();
    let mut found = Vec::new();
    for line in list.lines() {
        let Some((method, path)) = line.split(" | ").next().unwrap().split_once(' ') else {
            continue;
        };
        let Some(path) = path.strip_prefix("/v1/") else {
            continue;
        };
        if mounts.contains(&path.split('/').next().unwrap()) {
            found.push((method.to_owned(), path.replace(['{', '}', '*'], "")));
        }
    }
    assert!(found.len() > 150, "{} routes", found.len());
    found
}

/// Where a client has no token yet, or brings something else that is checked.
const WITHOUT_A_TOKEN: [&str; 13] = [
    "auth/approle/login",
    "auth/cert/login",
    "auth/jwt/login",
    "auth/kubernetes/login",
    "auth/ldap/login/username",
    "auth/oidc/login",
    "auth/userpass/login/username",
    "sys/health",
    "sys/init",
    "sys/seal-backends",
    "sys/seal-status",
    "sys/unseal",
    "sys/wrapping/unwrap",
];

// ── The token ────────────────────────────────────────────────────────────────

#[tokio::test]
async fn every_route_but_the_ones_named_here_wants_a_token_of_this_vault() {
    let vault = Vault::open().await;
    let expired = vault
        .token(CreateTokenParams {
            policies: Some(vec!["root".into()]),
            ..Default::default()
        })
        .await;
    {
        let mut tokens = vault.state.token_store.write().await;
        let mut token = tokens.lookup(&expired).unwrap().clone();
        token.expires_at = Some(chrono::Utc::now() - chrono::Duration::seconds(1));
        tokens.insert_direct(token);
    }
    let mut seen = 0;
    for (method, path) in routes() {
        if WITHOUT_A_TOKEN.contains(&path.as_str()) {
            seen += 1;
            continue;
        }
        for token in ["", "not-a-token", &expired] {
            let (status, answer) = vault.ask(&method, &path, token, json!({})).await;
            assert_eq!(status, 403, "{method} {path} with {token:?}: {answer}");
        }
        // The token of the operator gets as far as the handler.
        if path != "sys/seal" && !path.ends_with("revoke-self") {
            let status = vault.status(&method, &path, &vault.root, json!({})).await;
            assert_ne!(status, 403, "{method} {path}");
        }
    }
    // `sys/init` is there for GET and POST.
    assert_eq!(seen, WITHOUT_A_TOKEN.len() + 1);
}

#[tokio::test]
async fn a_sealed_vault_answers_only_about_its_seal() {
    let vault = Vault::open().await;
    let status = vault
        .status("POST", "sys/seal", &vault.root, json!({}))
        .await;
    assert_eq!(status, 200);
    for (method, path) in routes() {
        let answers = WITHOUT_A_TOKEN[7..12].contains(&path.as_str());
        let status = vault.status(&method, &path, &vault.root, json!({})).await;
        assert_eq!(status != 503, answers, "{method} {path}: {status}");
    }
}

#[tokio::test]
async fn only_enough_different_shares_of_the_key_open_a_vault() {
    let vault = Vault::open().await;
    let shares = vault.state.seal_state.read().await.key_shares.clone();
    let none = json!({});
    let sealed = vault.status("POST", "sys/seal", &vault.root, none.clone());
    assert_eq!(sealed.await, 200);
    let other_shares = ["01aa", "02bb"].map(str::to_owned);
    let made_up = ["01", "02"].map(|x| format!("{x}{}", "ab".repeat(32)));
    let twice = [shares[0].clone(), shares[0].clone()];
    let mixed = [shares[0].clone(), made_up[1].clone()];
    for keys in [&other_shares, &made_up, &twice, &mixed] {
        for key in keys {
            let _ = vault
                .ask("POST", "sys/unseal", "", json!({"key": key}))
                .await;
        }
        let (_, seal) = vault.ask("GET", "sys/seal-status", "", none.clone()).await;
        assert_eq!(seal["data"]["sealed"], true, "{keys:?}");
        let again = json!({"reset": true});
        assert_eq!(vault.status("POST", "sys/unseal", "", again).await, 200);
    }
    for key in &shares[1..3] {
        let (status, _) = vault
            .ask("POST", "sys/unseal", "", json!({"key": key}))
            .await;
        assert_eq!(status, 200);
    }
    let (_, seal) = vault.ask("GET", "sys/seal-status", "", none).await;
    assert_eq!(seal["data"]["sealed"], false);
}

#[tokio::test]
async fn a_token_is_good_for_the_uses_it_was_made_for() {
    let vault = Vault::open().await;
    let twice = vault
        .token(CreateTokenParams {
            num_uses: Some(2),
            ..Default::default()
        })
        .await;
    for expected in [200, 200, 403, 403] {
        let status = vault
            .status("GET", "auth/token/lookup-self", &twice, json!({}))
            .await;
        assert_eq!(status, expected);
    }
}

#[tokio::test]
async fn a_token_that_is_bound_to_addresses_works_from_there() {
    let vault = Vault::open().await;
    let here = vault
        .token(CreateTokenParams {
            bound_cidrs: Some(vec!["192.0.2.0/24".into(), "2001:db8::1".into()]),
            ..Default::default()
        })
        .await;
    for (from, expected) in [
        (Some("192.0.2.7:5000"), 200),
        (Some("[::ffff:192.0.2.7]:5000"), 200),
        (Some("[2001:db8::1]:5000"), 200),
        (Some("[2001:db8::2]:5000"), 403),
        (Some("198.51.100.7:5000"), 403),
        (None, 403),
    ] {
        let (status, _) = vault
            .ask_from(from, "GET", "auth/token/lookup-self", &here, json!({}))
            .await;
        assert_eq!(status, expected, "{from:?}");
    }
}

#[tokio::test]
async fn a_login_gives_a_token_with_the_bindings_of_its_user() {
    let vault = Vault::open().await;
    let user = json!({"password": "correct horse", "token_bound_cidrs": ["192.0.2.0/24"]});
    let path = "auth/userpass/users/alice";
    assert_eq!(vault.status("POST", path, &vault.root, user).await, 200);
    let password = json!({"password": "correct horse"});
    let (status, made) = vault
        .ask("POST", "auth/userpass/login/alice", "", password)
        .await;
    assert_eq!(status, 200);
    let token = made["auth"]["client_token"].as_str().unwrap();
    for (from, expected) in [("192.0.2.7:1", 200), ("198.51.100.7:1", 403)] {
        let (status, _) = vault
            .ask_from(
                Some(from),
                "GET",
                "auth/token/lookup-self",
                token,
                json!({}),
            )
            .await;
        assert_eq!(status, expected, "{from}");
    }
}

// ── The policies ─────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_method_needs_its_capability() {
    let vault = Vault::open().await;
    let secret = json!({"value": "one"});
    for (capability, allowed) in [
        ("read", vec!["GET there"]),
        ("list", vec!["LIST"]),
        ("create", vec!["POST new", "PUT new"]),
        ("update", vec!["POST there", "PUT there"]),
        ("delete", vec!["DELETE there"]),
        ("sudo", vec![]),
        ("deny", vec![]),
    ] {
        let hcl = format!(r#"path "secret/*" {{ capabilities = ["{capability}"] }}"#);
        let token = vault.with_policy(capability, &hcl).await;
        for (what, method, path) in [
            ("GET there", "GET", "secret/there"),
            ("LIST", "GET", "secret/dir?list=true"),
            ("LIST", "GET", "secret/dir?l%69st=true"),
            ("POST new", "POST", "secret/new"),
            ("PUT new", "PUT", "secret/new"),
            ("POST there", "POST", "secret/there"),
            ("PUT there", "PUT", "secret/there"),
            ("DELETE there", "DELETE", "secret/there"),
        ] {
            let root = &vault.root;
            let there = vault.status("POST", "secret/there", root, secret.clone());
            assert_eq!(there.await, 200);
            let gone = vault.status("DELETE", "secret/new", root, json!({}));
            assert_eq!(gone.await, 200);
            let expected = if allowed.contains(&what) { 200 } else { 403 };
            let status = vault.status(method, path, &token, secret.clone()).await;
            assert_eq!(status, expected, "{capability}: {method} {path}");
        }
    }
}

#[tokio::test]
async fn a_list_of_names_needs_list_and_reading_needs_read() {
    let vault = Vault::open().await;
    let list = vault
        .with_policy("lists", r#"path "*" { capabilities = ["list"] }"#)
        .await;
    let read = vault
        .with_policy("reads", r#"path "*" { capabilities = ["read"] }"#)
        .await;
    for path in [
        "auth/approle/role",
        "auth/jwt/role",
        "auth/userpass/users",
        "database/roles",
        "identity/entity",
        "pki/certs",
        "sys/policies/acl",
        "transit/keys",
    ] {
        assert_eq!(
            vault.status("GET", path, &list, json!({})).await,
            200,
            "{path}"
        );
        assert_eq!(
            vault.status("GET", path, &read, json!({})).await,
            403,
            "{path}"
        );
    }
    // `list` in the query changes nothing where the answer is not a list.
    let write = json!({"data": {"value": "one"}});
    let root = &vault.root;
    assert_eq!(vault.status("POST", "kv/data/a", root, write).await, 200);
    for path in ["kv/data/a?list=true", "sys/mounts?list=true"] {
        assert_eq!(
            vault.status("GET", path, &list, json!({})).await,
            403,
            "{path}"
        );
        assert_eq!(
            vault.status("GET", path, &read, json!({})).await,
            200,
            "{path}"
        );
    }
}

#[tokio::test]
async fn the_settings_and_roles_of_the_logins_need_a_policy_for_them() {
    let vault = Vault::open().await;
    let nobody = vault.with_policies(&["default"]).await;
    let setter = vault
        .with_policy(
            "setter",
            r#"path "auth/+/config" { capabilities = ["read", "update"] }
               path "auth/+/role/*" { capabilities = ["read", "update", "delete"] }"#,
        )
        .await;
    let jwt = json!({"bound_issuer": "https://id.example.com"});
    let role = json!({"role_type": "jwt", "bound_subject": "alice"});
    let account = json!({
        "bound_service_account_names": ["web"],
        "bound_service_account_namespaces": ["default"],
    });
    for (method, path, body) in [
        ("POST", "auth/jwt/config", jwt.clone()),
        ("GET", "auth/jwt/config", json!({})),
        ("POST", "auth/oidc/config", jwt),
        ("POST", "auth/kubernetes/config", json!({})),
        ("GET", "auth/kubernetes/config", json!({})),
        ("POST", "auth/jwt/role/dev", role.clone()),
        ("GET", "auth/jwt/role/dev", json!({})),
        ("POST", "auth/oidc/role/dev", role),
        ("POST", "auth/kubernetes/role/dev", account),
        ("POST", "auth/approle/role/dev", json!({})),
        ("DELETE", "auth/approle/role/dev", json!({})),
    ] {
        let status = vault.status(method, path, &nobody, body.clone()).await;
        assert_eq!(status, 403, "{method} {path}");
        let status = vault.status(method, path, &setter, body).await;
        assert_eq!(status, 200, "{method} {path}");
    }
}

#[tokio::test]
async fn what_touches_everybody_needs_sudo_as_well() {
    let vault = Vault::open().await;
    let all = r#"["create", "read", "update", "delete", "list"]"#;
    let plain = vault
        .with_policy("plain", &format!(r#"path "*" {{ capabilities = {all} }}"#))
        .await;
    let sudo = r#"["create", "read", "update", "delete", "list", "sudo"]"#;
    let sudo = vault
        .with_policy("sudo", &format!(r#"path "*" {{ capabilities = {sudo} }}"#))
        .await;
    for (method, path, body) in [
        ("GET", "auth/token/accessors", json!({})),
        ("POST", "auth/token/create-orphan", json!({})),
        ("POST", "auth/token/revoke-orphan", json!({"token": "none"})),
        ("GET", "sys/audit", json!({})),
        ("PUT", "sys/audit/file", json!({"type": "file"})),
        ("DELETE", "sys/audit/file", json!({})),
        ("POST", "sys/auth/other", json!({"type": "userpass"})),
        ("DELETE", "sys/auth/other", json!({})),
        ("POST", "sys/leases/lookup", json!({"prefix": ""})),
        ("POST", "sys/seal", json!({})),
    ] {
        let status = vault.status(method, path, &plain, body.clone()).await;
        assert_eq!(status, 403, "{method} {path}");
        let status = vault.status(method, path, &sudo, body).await;
        assert_eq!(status, 200, "{method} {path}");
    }
}

#[tokio::test]
async fn the_closest_rule_of_all_policies_decides_and_deny_wins() {
    let vault = Vault::open().await;
    let wide = r#"path "secret/*" { capabilities = ["read"] }"#;
    let shut = r#"path "secret/team/+/key" { capabilities = ["deny"] }"#;
    vault.with_policy("wide", wide).await;
    vault.with_policy("shut", shut).await;
    vault
        .with_policy(
            "open",
            r#"path "secret/team/+/key" { capabilities = ["read"] }"#,
        )
        .await;
    for path in ["secret/team/a/key", "secret/team/a/other", "secret/x"] {
        let stored = vault.status("POST", path, &vault.root, json!({"v": 1}));
        assert_eq!(stored.await, 200);
    }
    for (policies, path, expected) in [
        (&["wide"][..], "secret/team/a/key", 200),
        (&["wide", "shut"], "secret/team/a/key", 403),
        (&["shut", "wide", "open"], "secret/team/a/key", 403),
        (&["wide", "shut"], "secret/team/a/other", 200),
        (&["wide", "shut"], "secret/x", 200),
        (&["open"], "secret/x", 403),
        (&["no-such-policy"], "secret/x", 403),
    ] {
        let token = vault.with_policies(policies).await;
        let status = vault.status("GET", path, &token, json!({})).await;
        assert_eq!(status, expected, "{policies:?} {path}");
    }
}

#[tokio::test]
async fn the_policy_sees_the_path_that_the_handler_sees() {
    let vault = Vault::open().await;
    let stored = vault.status("POST", "secret/shut/key", &vault.root, json!({"v": 1}));
    assert_eq!(stored.await, 200);
    let token = vault
        .with_policy(
            "paths",
            r#"path "secret/*" { capabilities = ["read"] }
               path "secret/shut/*" { capabilities = ["deny"] }
               path "auth/approle/role/+" { capabilities = ["update"] }"#,
        )
        .await;
    for path in ["secret/shut/key", "secret/shut%2Fkey", "secret/%73hut/key"] {
        assert_eq!(
            vault.status("GET", path, &token, json!({})).await,
            403,
            "{path}"
        );
    }
    // One name in the path stays one name.
    let two = "auth/approle/role/a%2Fsecret-id";
    assert_eq!(vault.status("POST", two, &token, json!({})).await, 400);
}

#[tokio::test]
async fn a_policy_can_name_the_parameters_of_a_request() {
    let vault = Vault::open().await;
    let token = vault
        .with_policy(
            "parameters",
            r#"path "secret/a" {
                 capabilities = ["create", "update"]
                 required_parameters = ["ticket"]
                 denied_parameters = { "owner" = [] }
               }
               path "secret/b" {
                 capabilities = ["create", "update"]
                 allowed_parameters = { "note" = [] }
               }
               path "secret/c" {
                 capabilities = ["read"]
                 min_wrapping_ttl = "1m"
               }"#,
        )
        .await;
    for (path, body, expected) in [
        ("secret/a", json!({"ticket": 7}), 200),
        ("secret/a", json!({"ticket": 7, "other": 1}), 200),
        ("secret/a", json!({"other": 1}), 403),
        ("secret/a", json!({"ticket": 7, "owner": "bob"}), 403),
        ("secret/b", json!({"note": "x"}), 200),
        ("secret/b", json!({"note": "x", "other": 1}), 403),
        ("secret/b", json!("text"), 400),
    ] {
        let status = vault.status("POST", path, &token, body.clone()).await;
        assert_eq!(status, expected, "{path} {body}");
    }
    let (_, stored) = vault.ask("GET", "secret/b", &vault.root, json!({})).await;
    assert_eq!(stored["data"], json!({"note": "x"}));
    // This server does not wrap its answers, so it gives none that has to be.
    let stored = vault.status("POST", "secret/c", &vault.root, json!({"v": 1}));
    assert_eq!(stored.await, 200);
    assert_eq!(
        vault.status("GET", "secret/c", &token, json!({})).await,
        403
    );
}

#[test]
fn a_policy_that_is_not_understood_is_refused() {
    for hcl in [
        r#"path "a" { capabilities = ["read", "dney"] }"#,
        r#"path "a" { capabilities = ["read"] } path "b" { capabilities = ["deny"]"#,
        r#"path "a" { capabilities = ["update"] allowed_parameters = { "p" = ["x"] } }"#,
        r#"path "a" { policy = "read" }"#,
        "secret can be read by everybody",
    ] {
        assert!(Policy::parse("p", hcl).is_err(), "{hcl}");
    }
    assert!(Policy::parse("p", "").unwrap().rules.is_empty());
}

// ── New tokens ───────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_new_token_has_no_more_than_the_one_that_makes_it() {
    let vault = Vault::open().await;
    let maker = r#"path "auth/token/create" { capabilities = ["update"] }"#;
    let maker = vault.with_policy("maker", maker).await;
    let boss = r#"path "auth/token/create" { capabilities = ["update", "sudo"] }"#;
    let boss = vault.with_policy("boss", boss).await;
    let path = "auth/token/create";
    for (body, by_maker, by_boss, by_root) in [
        (json!({"policies": ["maker"]}), 200, 200, 200),
        (json!({}), 200, 200, 200),
        (json!({"policies": ["other"]}), 403, 200, 200),
        (json!({"policies": ["root"]}), 403, 403, 200),
        (json!({"no_parent": true}), 403, 200, 200),
        (json!({"period": "1h"}), 403, 200, 200),
        (json!({"id": "chosen-by-hand"}), 403, 200, 400),
        (json!({"bound_cidrs": ["not an address"]}), 400, 400, 400),
    ] {
        for (token, expected) in [(&maker, by_maker), (&boss, by_boss), (&vault.root, by_root)] {
            let (status, answer) = vault.ask("POST", path, token, body.clone()).await;
            assert_eq!(status, expected, "{body}: {answer}");
        }
    }
    let (_, made) = vault.ask("POST", path, &maker, json!({})).await;
    assert_eq!(made["auth"]["policies"], json!(["maker"]));
}

#[tokio::test]
async fn the_limits_of_a_token_are_not_left_behind_by_a_new_one() {
    let vault = Vault::open().await;
    let maker = r#"path "auth/token/create" { capabilities = ["update"] }"#;
    vault.with_policy("maker", maker).await;
    let limited = |bound: Option<Vec<String>>, uses| CreateTokenParams {
        policies: Some(vec!["maker".into()]),
        bound_cidrs: bound,
        num_uses: uses,
        ..Default::default()
    };
    let path = "auth/token/create";
    let few = vault.token(limited(None, Some(5))).await;
    assert_eq!(vault.status("POST", path, &few, json!({})).await, 403);

    let bound = limited(Some(vec!["192.0.2.0/24".into()]), None);
    let bound = vault.token(bound).await;
    let from = Some("192.0.2.7:1");
    let (status, made) = vault.ask_from(from, "POST", path, &bound, json!({})).await;
    assert_eq!(status, 200);
    let child = made["auth"]["client_token"].as_str().unwrap();
    let own = "auth/token/lookup-self";
    let (status, seen) = vault.ask_from(from, "GET", own, child, json!({})).await;
    assert_eq!(status, 200);
    assert_eq!(seen["data"]["bound_cidrs"], json!(["192.0.2.0/24"]));
    let wider = json!({"bound_cidrs": ["0.0.0.0/0"]});
    let (status, _) = vault.ask_from(from, "POST", path, &bound, wider).await;
    assert_eq!(status, 403);
}

#[tokio::test]
async fn an_expired_token_is_not_renewed() {
    let vault = Vault::open().await;
    let old = vault.token(CreateTokenParams::default()).await;
    {
        let mut tokens = vault.state.token_store.write().await;
        let mut token = tokens.lookup(&old).unwrap().clone();
        token.expires_at = Some(chrono::Utc::now() - chrono::Duration::seconds(1));
        tokens.insert_direct(token);
    }
    let body = json!({"token": old, "increment": "1h"});
    let status = vault.status("POST", "auth/token/renew", &vault.root, body);
    assert_eq!(status.await, 403);
}

// ── Answers ──────────────────────────────────────────────────────────────────

#[tokio::test]
async fn an_answer_does_not_hold_a_secret_that_was_put_in() {
    let vault = Vault::open().await;
    let root = &vault.root;
    let marker = "KEEPTHISTOYOURSELF";
    let puts = [
        (
            "auth/ldap/config",
            json!({
                "url": "ldap://ldap.example.com", "starttls": true, "tls_min_version": "tls12",
                "bind_dn": "cn=vault", "bind_pass": marker, "user_dn": "", "user_attr": "",
                "group_dn": "", "group_attr": "", "group_filter": "", "certificate": "",
                "token_ttl": 1, "token_max_ttl": 1,
            }),
        ),
        ("auth/oidc/config", json!({"oidc_client_secret": marker})),
        (
            "auth/kubernetes/config",
            json!({"token_reviewer_jwt": marker}),
        ),
        ("auth/userpass/users/alice", json!({"password": marker})),
        (
            "aws/config/root",
            json!({"access_key": "id", "secret_key": marker}),
        ),
        (
            "database/config/url",
            json!({
                "connection_url": format!("postgresql://app:{marker}@db.example.com/x"),
            }),
        ),
        (
            "database/config/slash",
            json!({
                "connection_url": format!("postgresql://app:a/{marker}@db.example.com/x"),
            }),
        ),
        (
            "database/config/dsn",
            json!({
                "connection_url": format!("app:{marker}@tcp(db.example.com:3306)/x"),
            }),
        ),
        (
            "database/config/words",
            json!({
                "connection_url": format!("host=db.example.com password={marker}"),
            }),
        ),
        (
            "database/config/query",
            json!({
                "connection_url": format!("postgresql://db.example.com/x?PassWord={marker}"),
            }),
        ),
        (
            "ssh/config/ca",
            json!({
                "generate_signing_key": false, "private_key": marker, "public_key": "public",
            }),
        ),
        (
            "totp/keys/url",
            json!({
                "url": format!("otpauth://totp/a:b?secret={marker}"),
            }),
        ),
        ("totp/keys/key", json!({"key": "S0VFUFRISVNUT1lPVVJTRUxG"})),
    ];
    for (path, body) in puts {
        let (status, answer) = vault.ask("POST", path, root, body).await;
        assert_eq!(status, 200, "{path}: {answer}");
        for hidden in [marker, "otpauth"] {
            assert!(!answer.to_string().contains(hidden), "{path}: {answer}");
        }
        let (_, answer) = vault.ask("GET", path, root, json!({})).await;
        assert!(!answer.to_string().contains(marker), "{path}: {answer}");
        assert!(!answer.to_string().contains("password_hash"), "{answer}");
    }
    let (_, answer) = vault
        .ask("GET", "database/config/url", root, json!({}))
        .await;
    assert_eq!(
        answer["data"]["connection_url"],
        "postgresql://app:*****@db.example.com/x"
    );
}

#[tokio::test]
async fn a_token_and_a_secret_id_are_not_in_what_is_said_about_them() {
    let vault = Vault::open().await;
    let root = &vault.root;
    let other = vault.token(CreateTokenParams::default()).await;
    let accessor = {
        let tokens = vault.state.token_store.read().await;
        tokens.lookup(&other).unwrap().accessor.clone()
    };
    let (status, answer) = vault
        .ask(
            "POST",
            "auth/token/lookup-accessor",
            root,
            json!({"accessor": accessor}),
        )
        .await;
    assert_eq!(status, 200);
    assert_eq!(answer["data"]["id"], "");
    assert!(!answer.to_string().contains(&other));

    let role = "auth/approle/role/web";
    assert_eq!(vault.status("POST", role, root, json!({})).await, 200);
    let path = format!("{role}/secret-id");
    let (_, made) = vault.ask("POST", &path, root, json!({})).await;
    let secret_id = made["data"]["secret_id"].as_str().unwrap();
    let path = format!("{role}/secret-id/lookup");
    let (status, answer) = vault
        .ask("POST", &path, root, json!({"secret_id": secret_id}))
        .await;
    assert_eq!(status, 200);
    assert!(!answer.to_string().contains(secret_id));
    assert_eq!(
        answer["data"]["accessor"],
        made["data"]["secret_id_accessor"]
    );
}
