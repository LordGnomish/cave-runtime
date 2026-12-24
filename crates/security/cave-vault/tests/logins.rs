// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What a login gives: the policies that whoever wrote the user or the role
//! may give, for as long as they say.

mod common;

use cave_vault::auth::userpass::UserpassEntry;
use common::Vault;
use serde_json::{Value, json};

/// The routes that write who gets which policies, each with a body and the
/// name that the policies have in it.
fn writes() -> Vec<(&'static str, Value, &'static str)> {
    let account = json!({
        "bound_service_account_names": ["web"], "bound_service_account_namespaces": ["dev"],
    });
    let subject = json!({"bound_subject": "alice"});
    vec![
        (
            "auth/userpass/users/a",
            json!({"password": "one"}),
            "policies",
        ),
        (
            "auth/userpass/users/a",
            json!({"password": "one"}),
            "token_policies",
        ),
        ("auth/approle/role/a", json!({}), "token_policies"),
        ("auth/approle/role/a", json!({}), "policies"),
        ("auth/jwt/role/a", subject.clone(), "token_policies"),
        ("auth/oidc/role/a", subject, "token_policies"),
        ("auth/kubernetes/role/a", account, "token_policies"),
        ("auth/ldap/groups/a", json!({}), "policies"),
        ("auth/ldap/users/a", json!({}), "policies"),
        (
            "auth/cert/certs/a",
            json!({"certificate": ""}),
            "token_policies",
        ),
    ]
}

/// A token that may write everything about logins, and has the policy `web`.
async fn writer(vault: &Vault) -> String {
    vault
        .with_policy("web", r#"path "secret/web" { capabilities = ["read"] }"#)
        .await;
    let hcl = r#"path "auth/*" { capabilities = ["create", "update"] }
                 path "auth/token/create" { capabilities = ["deny"] }"#;
    vault.with_policy("writer", hcl).await;
    vault.with_policies(&["writer", "web"]).await
}

#[tokio::test]
async fn whoever_writes_a_login_gives_the_policies_they_have() {
    for (path, body, name) in writes() {
        let vault = Vault::open().await;
        let writer = writer(&vault).await;
        let boss = r#"path "auth/*" { capabilities = ["update", "sudo"] }"#;
        let boss = vault.with_policy("boss", boss).await;
        for (policies, by_writer, by_boss, by_root) in [
            (json!(["web"]), 200, 200, 200),
            (json!(["web", "default"]), 200, 200, 200),
            (json!(["other"]), 403, 200, 200),
            (json!(["web", "boss"]), 403, 200, 200),
            (json!(["root"]), 400, 400, 400),
            (json!(["web", "root"]), 400, 400, 400),
        ] {
            let mut body = body.clone();
            body[name] = policies;
            for (token, expected) in [
                (&writer, by_writer),
                (&boss, by_boss),
                (&vault.root, by_root),
            ] {
                let (status, answer) = vault.ask("POST", path, token, body.clone()).await;
                assert_eq!(status, expected, "{path} {body}: {answer}");
            }
        }
    }
}

/// The one who sets a password can sign in with it.
#[tokio::test]
async fn a_password_is_set_by_whoever_may_give_the_policies_of_the_user() {
    let vault = Vault::open().await;
    let writer = writer(&vault).await;
    for (user, policies, expected) in [("a", json!(["web"]), 200), ("b", json!(["other"]), 403)] {
        let path = format!("auth/userpass/users/{user}");
        let body = json!({"password": "one", "policies": policies});
        assert_eq!(vault.status("POST", &path, &vault.root, body).await, 200);
        for body in [
            json!({"password": "two"}),
            json!({"password": "two", "policies": ["web"]}),
        ] {
            let path = format!("{path}/password");
            assert_eq!(vault.status("POST", &path, &writer, body).await, expected);
        }
        let known = if expected == 200 { "two" } else { "one" };
        assert_eq!(vault.sign_in(user, known).await.0, 200);
    }
}

/// So does whoever decides which keys a login is checked with.
#[tokio::test]
async fn the_keys_of_a_login_are_set_by_whoever_may_give_the_policies_of_its_roles() {
    let vault = Vault::open().await;
    let writer = writer(&vault).await;
    for (path, mut role, _) in writes() {
        let Some((mount, _)) = path.split_once("/role/") else {
            continue;
        };
        if mount == "auth/approle" {
            continue;
        }
        let config = format!("{mount}/config");
        assert_eq!(
            vault.status("POST", &config, &writer, json!({})).await,
            200,
            "{config}"
        );
        role["token_policies"] = json!(["other"]);
        assert_eq!(vault.status("POST", path, &vault.root, role).await, 200);
        assert_eq!(
            vault.status("POST", &config, &writer, json!({})).await,
            403,
            "{config}"
        );
        assert_eq!(
            vault.status("POST", &config, &vault.root, json!({})).await,
            200,
            "{config}"
        );
        assert_eq!(
            vault.status("DELETE", path, &vault.root, json!({})).await,
            200
        );
    }
    // And whoever chooses the id of a role.
    let role = "auth/approle/role/a";
    let body = json!({"token_policies": ["other"], "bind_secret_id": false});
    assert_eq!(vault.status("POST", role, &vault.root, body).await, 200);
    let id = json!({"role_id": "chosen"});
    let path = format!("{role}/role-id");
    assert_eq!(vault.status("POST", &path, &writer, id.clone()).await, 403);
    assert_eq!(vault.status("POST", &path, &vault.root, id).await, 200);
}

/// A user from before the policies were compared.
#[tokio::test]
async fn no_login_gives_the_policy_root() {
    let vault = Vault::open().await;
    let user = json!({"password": "one"});
    let path = "auth/userpass/users/a";
    assert_eq!(vault.status("POST", path, &vault.root, user).await, 200);
    {
        let mut store = vault.state.userpass_store.write().await;
        store.users.get_mut("a").unwrap().policies = vec!["root".into()];
    }
    let (status, answer) = vault.sign_in("a", "one").await;
    assert_eq!(status, 400, "{answer}");
}

// ── Passwords ────────────────────────────────────────────────────────────────

async fn stored(vault: &Vault, user: &str) -> String {
    let store = vault.state.userpass_store.read().await;
    store.users[user].password_hash.clone()
}

#[tokio::test]
async fn a_password_is_kept_as_an_argon2id_record() {
    let vault = Vault::open().await;
    for user in ["a", "b"] {
        let path = format!("auth/userpass/users/{user}");
        let body = json!({"password": "one"});
        assert_eq!(vault.status("POST", &path, &vault.root, body).await, 200);
        assert!(stored(&vault, user).await.starts_with("$argon2id$"));
    }
    // Each has its own salt.
    assert_ne!(stored(&vault, "a").await, stored(&vault, "b").await);
    let body = json!({"password": "two"});
    let path = "auth/userpass/users/a/password";
    assert_eq!(vault.status("POST", path, &vault.root, body).await, 200);
    assert!(stored(&vault, "a").await.starts_with("$argon2id$"));
    for (user, password, expected) in [
        ("a", "two", 200),
        ("a", "one", 403),
        ("a", "", 403),
        ("b", "one", 200),
        ("nobody", "one", 403),
        ("a", &"x".repeat(1025), 403),
    ] {
        let status = vault.sign_in(user, password).await.0;
        assert_eq!(status, expected, "{user} {password:?}");
    }
    for password in ["".to_owned(), "x".repeat(1025)] {
        let body = json!({"password": password});
        let status = vault.status("POST", "auth/userpass/users/c", &vault.root, body);
        assert_eq!(status.await, 400);
    }
}

#[tokio::test]
async fn an_earlier_record_is_made_anew_at_a_good_sign_in() {
    let vault = Vault::open().await;
    let digest = ring::digest::digest(&ring::digest::SHA256, b"one");
    let earlier = hex::encode(digest.as_ref());
    let entry = UserpassEntry {
        username: "a".into(),
        password_hash: earlier.clone(),
        policies: vec!["web".into()],
        token_ttl: 60,
        token_max_ttl: 0,
        token_bound_cidrs: Vec::new(),
    };
    vault
        .state
        .userpass_store
        .write()
        .await
        .users
        .insert("a".into(), entry);
    for wrong in ["two", &earlier, &"x".repeat(1025)] {
        assert_eq!(vault.sign_in("a", wrong).await.0, 403);
        assert_eq!(stored(&vault, "a").await, earlier);
    }
    assert_eq!(vault.sign_in("a", "one").await.0, 200);
    let renewed = stored(&vault, "a").await;
    assert!(renewed.starts_with("$argon2id$"), "{renewed}");
    assert_eq!(vault.sign_in("a", "one").await.0, 200);
    assert_eq!(vault.sign_in("a", "two").await.0, 403);
    assert_eq!(stored(&vault, "a").await, renewed);
}

/// A setting that is not known is not left out without a word.
#[tokio::test]
async fn a_user_and_a_role_have_the_settings_that_are_known() {
    let vault = Vault::open().await;
    for (path, body) in [
        (
            "auth/userpass/users/a",
            json!({"password": "one", "token_num_uses": 1}),
        ),
        (
            "auth/userpass/users/a",
            json!({"password": "one", "password_hash": "$2b$"}),
        ),
        ("auth/approle/role/a", json!({"token_num_uses": 1})),
    ] {
        let status = vault.status("POST", path, &vault.root, body.clone()).await;
        assert_eq!(status, 422, "{path} {body}");
    }
}

// ── How long ─────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_login_gives_a_token_that_ends_when_its_user_says() {
    let vault = Vault::open().await;
    let times = json!({"token_ttl": "1h", "token_max_ttl": "90m"});
    let mut user = times.clone();
    user["password"] = json!("one");
    let user = vault.status("POST", "auth/userpass/users/a", &vault.root, user);
    assert_eq!(user.await, 200);
    let role = "auth/approle/role/a";
    let mut body = times;
    body["bind_secret_id"] = json!(false);
    assert_eq!(vault.status("POST", role, &vault.root, body).await, 200);
    let (_, id) = vault
        .ask("GET", &format!("{role}/role-id"), &vault.root, json!({}))
        .await;
    let id = json!({"role_id": id["data"]["role_id"]});
    for (_, made) in [
        vault.sign_in("a", "one").await,
        vault.ask("POST", "auth/approle/login", "", id).await,
    ] {
        let token = made["auth"]["client_token"].as_str().unwrap();
        let renew = json!({"increment": "5h"});
        let (status, renewed) = vault
            .ask("POST", "auth/token/renew-self", token, renew)
            .await;
        assert_eq!(status, 200);
        let left = renewed["auth"]["lease_duration"].as_i64().unwrap();
        assert!((5390..=5400).contains(&left), "{left}");
    }
}

/// A program that only renews goes on for a month.
#[tokio::test]
async fn a_login_without_settings_gives_a_token_for_up_to_32_days() {
    let vault = Vault::open().await;
    let user = json!({"password": "one"});
    let made = vault.status("POST", "auth/userpass/users/a", &vault.root, user);
    assert_eq!(made.await, 200);
    let (_, made) = vault.sign_in("a", "one").await;
    let token = made["auth"]["client_token"].as_str().unwrap();
    let half_an_hour = chrono::Duration::minutes(30);
    let mut renewals = 0;
    let status = loop {
        {
            let mut tokens = vault.state.token_store.write().await;
            let mut token = tokens.lookup(token).unwrap().clone();
            token.created_at -= half_an_hour;
            token.expires_at = token.expires_at.map(|end| end - half_an_hour);
            tokens.insert_direct(token);
        }
        let renew = json!({"increment": "1h"});
        let status = vault.status("POST", "auth/token/renew-self", token, renew);
        match status.await {
            200 => renewals += 1,
            status => break status,
        }
        let tokens = vault.state.token_store.read().await;
        if tokens.lookup(token).unwrap().remaining_ttl() < 1800 {
            break 403;
        }
    };
    assert_eq!(status, 403);
    // 32 days have 1536 half hours, and the last one is not a whole one.
    assert!((1534..=1536).contains(&renewals), "{renewals}");
}

#[tokio::test]
async fn a_role_with_a_period_gives_tokens_with_it() {
    let vault = Vault::open().await;
    let role = "auth/approle/role/a";
    let body = json!({"period": "10m", "bind_secret_id": false});
    assert_eq!(vault.status("POST", role, &vault.root, body).await, 200);
    let id = json!({"role_id": "chosen"});
    let path = format!("{role}/role-id");
    assert_eq!(
        vault.status("POST", &path, &vault.root, id.clone()).await,
        200
    );
    let (_, made) = vault.ask("POST", "auth/approle/login", "", id).await;
    let left = made["auth"]["lease_duration"].as_i64().unwrap();
    assert!((590..=600).contains(&left), "{left}");
}

// ── Secret ids ───────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_secret_id_belongs_to_its_role() {
    let vault = Vault::open().await;
    for role in ["a", "b"] {
        let path = format!("auth/approle/role/{role}");
        assert_eq!(
            vault.status("POST", &path, &vault.root, json!({})).await,
            200
        );
    }
    let (_, made) = vault
        .ask(
            "POST",
            "auth/approle/role/a/secret-id",
            &vault.root,
            json!({}),
        )
        .await;
    let secret_id = json!({"secret_id": made["data"]["secret_id"]});
    let (_, id) = vault
        .ask("GET", "auth/approle/role/a/role-id", &vault.root, json!({}))
        .await;
    let mut login = secret_id.clone();
    login["role_id"] = id["data"]["role_id"].clone();
    for (role, expected) in [("b", 200), ("a", 403)] {
        let path = format!("auth/approle/role/{role}/secret-id/destroy");
        let status = vault.status("POST", &path, &vault.root, secret_id.clone());
        assert_eq!(status.await, 200);
        let signed_in = vault.status("POST", "auth/approle/login", "", login.clone());
        assert_eq!(signed_in.await, expected, "destroyed for {role}");
    }
}

#[tokio::test]
async fn a_secret_id_is_no_wider_than_its_role() {
    let vault = Vault::open().await;
    let role = "auth/approle/role/a";
    let limits = json!({
        "secret_id_ttl": "1h", "secret_id_num_uses": 5, "token_bound_cidrs": ["192.0.2.0/24"],
    });
    assert_eq!(vault.status("POST", role, &vault.root, limits).await, 200);
    let path = format!("{role}/secret-id");
    for (body, expected) in [
        (json!({}), 200),
        (
            json!({"ttl": "30m", "num_uses": 5, "cidr_list": ["192.0.2.128/25"]}),
            200,
        ),
        (json!({"cidr_list": ["192.0.2.7"]}), 200),
        (json!({"cidr_list": ["192.0.2.7/32"]}), 200),
        (json!({"ttl": "2h"}), 400),
        (json!({"ttl": "0"}), 400),
        (json!({"num_uses": 6}), 400),
        (json!({"num_uses": 0}), 400),
        (json!({"num_uses": -1}), 400),
        (json!({"cidr_list": ["192.0.0.0/16"]}), 400),
        (json!({"cidr_list": ["198.51.100.7"]}), 400),
        (json!({"cidr_list": ["not an address"]}), 400),
    ] {
        let (status, answer) = vault.ask("POST", &path, &vault.root, body.clone()).await;
        assert_eq!(status, expected, "{body}: {answer}");
    }
}

#[tokio::test]
async fn a_secret_id_that_has_ended_is_not_there() {
    let vault = Vault::open().await;
    let role = "auth/approle/role/a";
    assert_eq!(
        vault.status("POST", role, &vault.root, json!({})).await,
        200
    );
    let path = format!("{role}/secret-id");
    let (_, made) = vault
        .ask("POST", &path, &vault.root, json!({"ttl": "1h"}))
        .await;
    let secret_id = json!({"secret_id": made["data"]["secret_id"]});
    let lookup = format!("{path}/lookup");
    let found = vault.status("POST", &lookup, &vault.root, secret_id.clone());
    assert_eq!(found.await, 200);
    {
        let mut store = vault.state.approle_store.write().await;
        for entry in store.secret_ids.get_mut("a").unwrap().values_mut() {
            entry.expires_at = Some(chrono::Utc::now() - chrono::Duration::seconds(1));
        }
    }
    let found = vault.status("POST", &lookup, &vault.root, secret_id);
    assert_eq!(found.await, 404);
}

/// A renewal asks what a login would ask now.
#[tokio::test]
async fn a_token_is_renewed_as_long_as_its_user_or_role_is_there() {
    let vault = Vault::open().await;
    let user = "auth/userpass/users/a";
    let role = "auth/approle/role/a";
    let of_role = json!({"bind_secret_id": false, "token_policies": ["web"]});
    let id = json!({"role_id": "chosen"});
    let renew = "auth/token/renew-self";
    for (path, changed) in [
        (user, None),
        (
            user,
            Some(json!({"password": "one", "policies": ["other"]})),
        ),
        (role, None),
    ] {
        let of_user = json!({"password": "one", "policies": ["web"]});
        assert_eq!(vault.status("POST", user, &vault.root, of_user).await, 200);
        let made = vault.status("POST", role, &vault.root, of_role.clone());
        assert_eq!(made.await, 200);
        let chosen = format!("{role}/role-id");
        let chosen = vault.status("POST", &chosen, &vault.root, id.clone());
        assert_eq!(chosen.await, 200);
        let (_, made) = match path == user {
            true => vault.sign_in("a", "one").await,
            false => {
                vault
                    .ask("POST", "auth/approle/login", "", id.clone())
                    .await
            }
        };
        let token = made["auth"]["client_token"].as_str().unwrap();
        assert_eq!(vault.status("POST", renew, token, json!({})).await, 200);
        // The times are those of now.
        let mut shorter = match path == user {
            true => json!({"password": "one", "policies": ["web"]}),
            false => of_role.clone(),
        };
        shorter["token_max_ttl"] = json!("5m");
        assert_eq!(vault.status("POST", path, &vault.root, shorter).await, 200);
        let (_, renewed) = vault.ask("POST", renew, token, json!({})).await;
        let left = renewed["auth"]["lease_duration"].as_i64().unwrap();
        assert!((1..=300).contains(&left), "{left}");

        let (method, body) = match changed {
            Some(body) => ("POST", body),
            None => ("DELETE", json!({})),
        };
        assert_eq!(vault.status(method, path, &vault.root, body).await, 200);
        let other = json!({"token": token});
        for (path, by, body) in [
            (renew, token, json!({})),
            ("auth/token/renew", &vault.root, other),
        ] {
            assert_eq!(vault.status("POST", path, by, body).await, 400, "{path}");
        }
        // What it has left it keeps.
        let path = "auth/token/lookup-self";
        assert_eq!(vault.status("GET", path, token, json!({})).await, 200);
    }
}
