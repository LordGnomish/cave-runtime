// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! When a provider says that somebody is not active any more, the tokens of
//! that person end (RFC 7644 sections 3.5.1 and 3.5.2), or the answer says that
//! they have not.

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use cave_auth::okta::scim_router;
use cave_auth::tokens::{PATScope, TokenStore};
use cave_core::types::CaveRole;
use serde_json::{Value, json};
use tower::ServiceExt;

struct Provider {
    app: Router,
    store: TokenStore,
    path: String,
    token: String,
}

impl Provider {
    /// One user, and a token of theirs.
    async fn new(store: TokenStore) -> Self {
        let app = scim_router(Arc::new(store.clone()));
        let mut this = Self {
            app,
            store,
            path: "/scim/v2/Users".into(),
            token: String::new(),
        };
        let user = json!({"userName": "alice", "active": true});
        let (status, user) = this.send("POST", user).await;
        assert_eq!(status, StatusCode::CREATED);
        let id = user["id"].as_str().expect("an ID");
        this.path = format!("{}/{id}", this.path);
        let roles = vec![CaveRole::Developer];
        let id = id.parse().expect("a UUID");
        let token = this
            .store
            .create_pat(id, "t", roles, PATScope::Full, 1)
            .await;
        this.token = token.expect("a token");
        this
    }

    async fn send(&self, method: &str, body: Value) -> (StatusCode, Value) {
        let request = Request::builder()
            .method(method)
            .uri(&self.path)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .expect("a request");
        let answer = self.app.clone().oneshot(request).await.expect("an answer");
        let status = answer.status();
        let body = axum::body::to_bytes(answer.into_body(), 10_000).await;
        let body = serde_json::from_slice(&body.expect("the body"));
        (status, body.unwrap_or(Value::Null))
    }

    async fn has_token(&self) -> bool {
        self.store.read(&self.token).await.is_some()
    }

    async fn is_active(&self) -> bool {
        self.send("GET", Value::Null).await.1["active"] == true
    }
}

fn patch(operations: Value) -> Value {
    json!({
        "schemas": ["urn:ietf:params:scim:api:messages:2.0:PatchOp"],
        "Operations": operations,
    })
}

#[tokio::test]
async fn whoever_is_not_active_has_no_token() {
    for (method, body) in [
        ("PUT", json!({"userName": "alice", "active": false})),
        (
            "PATCH",
            patch(json!([{"op": "replace", "value": {"active": false}}])),
        ),
        (
            "PATCH",
            patch(json!([{"op": "replace", "path": "active", "value": false}])),
        ),
        (
            "PATCH",
            patch(json!([{"op": "Replace", "value": {"active": false}}])),
        ),
        (
            "PATCH",
            patch(json!([{"op": "Replace", "path": "Active", "value": false}])),
        ),
        // As some providers write it.
        (
            "PATCH",
            patch(json!([{"op": "Replace", "path": "active", "value": "False"}])),
        ),
        // To add a value to an attribute with one value is to replace it.
        (
            "PATCH",
            patch(json!([{"op": "add", "path": "active", "value": false}])),
        ),
        // The names of attributes are the same in small and capital letters
        // (RFC 7643 section 2.1).
        (
            "PATCH",
            json!({"operations": [{"OP": "replace", "Path": "active", "VALUE": false}]}),
        ),
        ("PUT", json!({"userName": "alice", "active": "False"})),
        ("PUT", json!({"userName": "alice", "Active": false})),
        // Null is the same as not there (RFC 7643 section 2.5).
        (
            "PATCH",
            patch(json!([{"op": "replace", "path": null, "value": {"active": false}}])),
        ),
        // The whole name of the attribute (section 3.10).
        (
            "PATCH",
            patch(json!([{
                "op": "replace",
                "value": {"urn:ietf:params:scim:schemas:core:2.0:User:active": false},
            }])),
        ),
        (
            "PATCH",
            patch(json!([{
                "op": "replace",
                "value": {"urn:ietf:params:scim:schemas:core:2.0:User": {"active": false}},
            }])),
        ),
        (
            "PATCH",
            patch(json!([{
                "op": "replace",
                "path": "urn:ietf:params:scim:schemas:core:2.0:User:active",
                "value": false,
            }])),
        ),
        (
            "PATCH",
            patch(json!([
                {"op": "replace", "path": "displayName", "value": "A"},
                {"op": "replace", "path": "active", "value": false},
            ])),
        ),
    ] {
        let provider = Provider::new(TokenStore::new(b"")).await;
        let (status, answer) = provider.send(method, body.clone()).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(answer["active"], false, "{body}");
        assert!(!provider.is_active().await, "{body}");
        assert!(!provider.has_token().await, "{body}");
    }
}

#[tokio::test]
async fn whoever_stays_active_keeps_the_token() {
    let provider = Provider::new(TokenStore::new(b"")).await;
    for (method, body) in [
        ("PUT", json!({"userName": "alice", "active": true})),
        (
            "PATCH",
            patch(json!([{"op": "replace", "path": "active", "value": true}])),
        ),
        (
            "PATCH",
            patch(json!([{"op": "replace", "value": {"displayName": "A"}}])),
        ),
        (
            "PATCH",
            patch(json!([{"op": "remove", "path": "displayName"}])),
        ),
        (
            "PATCH",
            patch(json!([{"op": "replace", "path": "displayName", "value": false}])),
        ),
        (
            "PATCH",
            patch(json!([{
                "op": "replace",
                "path": "emails[type eq \"work\"].value",
                "value": "a@example.com",
            }])),
        ),
        // Another attribute with that name, of an extension.
        (
            "PATCH",
            patch(json!([{
                "op": "replace",
                "path": "urn:example:params:scim:schemas:extension:2.0:User:active",
                "value": false,
            }])),
        ),
    ] {
        let (status, _) = provider.send(method, body.clone()).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(
            provider.is_active().await && provider.has_token().await,
            "{body}"
        );
    }
}

/// Section 3.12: `invalidValue`.
#[tokio::test]
async fn a_value_that_says_neither_is_an_error() {
    let provider = Provider::new(TokenStore::new(b"")).await;
    for value in [json!(0), json!("no"), json!(null), json!([false])] {
        for operation in [
            json!({"op": "replace", "path": "active", "value": value}),
            json!({"op": "replace", "value": {"active": value}}),
        ] {
            let (status, answer) = provider.send("PATCH", patch(json!([operation]))).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
            assert_eq!(answer["scimType"], "invalidValue", "{value}");
            assert!(provider.is_active().await, "{value}");
        }
    }
}

/// Section 3.12. Nobody is told that something was done that was not read.
#[tokio::test]
async fn a_request_that_cannot_be_read_is_an_error() {
    let provider = Provider::new(TokenStore::new(b"")).await;
    let one = |operation: Value| patch(json!([operation]));
    for (method, body, kind) in [
        ("PATCH", json!({}), "invalidSyntax"),
        ("PATCH", json!([]), "invalidSyntax"),
        ("PATCH", json!({"active": false}), "invalidSyntax"),
        ("PATCH", patch(json!([])), "invalidSyntax"),
        (
            "PATCH",
            patch(json!({"op": "replace", "path": "active", "value": false})),
            "invalidSyntax",
        ),
        ("PATCH", one(json!("replace")), "invalidSyntax"),
        (
            "PATCH",
            one(json!({"path": "active", "value": false})),
            "invalidSyntax",
        ),
        (
            "PATCH",
            one(json!({"op": "set", "path": "active", "value": false})),
            "invalidSyntax",
        ),
        (
            "PATCH",
            one(json!({"op": "replace", "value": false})),
            "invalidSyntax",
        ),
        ("PATCH", one(json!({"op": "replace"})), "invalidSyntax"),
        (
            "PATCH",
            one(json!({"op": "replace", "value": {"active": true, "Active": false}})),
            "invalidSyntax",
        ),
        (
            "PATCH",
            one(json!({"op": "replace", "path": "", "value": false})),
            "invalidPath",
        ),
        (
            "PATCH",
            one(json!({"op": "replace", "path": 1, "value": false})),
            "invalidPath",
        ),
        (
            "PATCH",
            one(json!({"op": "replace", "path": "active.value", "value": false})),
            "invalidPath",
        ),
        (
            "PATCH",
            one(json!({"op": "replace", "path": "active[value eq true]", "value": false})),
            "invalidPath",
        ),
        ("PATCH", one(json!({"op": "remove"})), "noTarget"),
        (
            "PATCH",
            one(json!({
                "op": "remove",
                "path": "urn:ietf:params:scim:schemas:core:2.0:User",
                "value": {"active": true},
            })),
            "noTarget",
        ),
        // Whoever has no value for it is neither active nor not.
        (
            "PATCH",
            one(json!({"op": "remove", "path": "active"})),
            "mutability",
        ),
        ("PUT", json!([]), "invalidSyntax"),
        ("PUT", json!({"active": false}), "invalidValue"),
        (
            "PUT",
            json!({"userName": "alice", "active": 0}),
            "invalidValue",
        ),
    ] {
        let (status, answer) = provider.send(method, body.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(answer["scimType"], kind, "{body}");
        assert!(
            provider.is_active().await && provider.has_token().await,
            "{body}"
        );
    }
}

/// Another server can stand still while it has the lock on the tokens.
#[cfg(unix)]
#[tokio::test]
async fn a_change_that_waits_holds_up_no_other_request() {
    use nix::fcntl::{Flock, FlockArg};

    let home = tempfile::TempDir::new().expect("a folder");
    for (method, body) in [
        ("PUT", json!({"userName": "alice", "active": false})),
        (
            "PATCH",
            patch(json!([{"op": "replace", "path": "active", "value": false}])),
        ),
        ("DELETE", Value::Null),
    ] {
        let store = TokenStore::in_folder(home.path()).expect("a store");
        let provider = Arc::new(Provider::new(store).await);
        let lock = std::fs::File::options()
            .write(true)
            .open(home.path().join("tokens.lock"))
            .expect("the file of the lock");
        let lock = Flock::lock(lock, FlockArg::LockExclusive).map_err(|(_, e)| e);
        let lock = lock.expect("the lock");
        let change = tokio::spawn({
            let provider = provider.clone();
            async move { provider.send(method, body).await.0 }
        });
        // Long enough for it to begin.
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let limit = std::time::Duration::from_secs(5);
        let read = tokio::time::timeout(limit, provider.is_active()).await;
        assert_eq!(read, Ok(true), "{method}");
        assert!(!change.is_finished(), "{method}");
        drop(lock);
        assert!(change.await.expect("an answer").is_success(), "{method}");
        assert!(!provider.is_active().await && !provider.has_token().await);
    }
}

/// A PUT that does not say `active` leaves it as it is when the user is written,
/// also if another request has changed it meanwhile.
#[cfg(unix)]
#[tokio::test]
async fn a_put_that_waits_leaves_active_as_it_is_then() {
    use nix::fcntl::{Flock, FlockArg};

    let home = tempfile::TempDir::new().expect("a folder");
    let store = TokenStore::in_folder(home.path()).expect("a store");
    let provider = Arc::new(Provider::new(store).await);
    let active = |value: bool| patch(json!([{"op": "replace", "path": "active", "value": value}]));
    assert_eq!(
        provider.send("PATCH", active(false)).await.0,
        StatusCode::OK
    );
    let lock = std::fs::File::options()
        .write(true)
        .open(home.path().join("tokens.lock"))
        .expect("the file of the lock");
    let lock = Flock::lock(lock, FlockArg::LockExclusive).map_err(|(_, e)| e);
    let lock = lock.expect("the lock");
    let put = tokio::spawn({
        let provider = provider.clone();
        async move { provider.send("PUT", json!({"userName": "bob"})).await }
    });
    // Long enough for it to begin.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(!put.is_finished());
    assert_eq!(provider.send("PATCH", active(true)).await.0, StatusCode::OK);
    drop(lock);
    let (status, user) = put.await.expect("an answer");
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        (&user["userName"], &user["active"]),
        (&json!("bob"), &json!(true))
    );
    assert!(provider.is_active().await);
}

#[cfg(unix)]
#[tokio::test]
async fn an_end_that_is_not_kept_is_not_confirmed() {
    let home = tempfile::TempDir::new().expect("a folder");
    let folder = home.path().join("data");
    for (method, body) in [
        ("PUT", json!({"userName": "alice", "active": false})),
        (
            "PATCH",
            patch(json!([{"op": "replace", "path": "active", "value": false}])),
        ),
        ("DELETE", Value::Null),
    ] {
        let store = TokenStore::in_folder(&folder).expect("a store");
        let provider = Provider::new(store).await;
        std::fs::remove_dir_all(&folder).expect("removed");
        let (status, _) = provider.send(method, body).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{method}");
        // The provider sends it again, so nothing says that it is done.
        assert!(provider.is_active().await, "{method}");
    }
}
