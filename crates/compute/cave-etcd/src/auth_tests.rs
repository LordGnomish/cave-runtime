// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
// Ported in part from etcd-io/etcd, Apache-2.0: Copyright The etcd Authors
//! Signing in and permissions, seen through the HTTP API.
//!
//! Most of these tests are ported from etcd (Apache-2.0,
//! Copyright The etcd Authors); each names the test it comes from:
//!   `server/auth/store_test.go`, `server/auth/range_perm_cache_test.go`,
//!   `tests/common/auth_test.go`, `tests/common/maintenance_auth_test.go`,
//!   `tests/integration/v3_auth_test.go`, `tests/e2e/ctl_v3_auth_test.go`.
//! Status, code and text of an error are what etcd's gateway answers with:
//! `api/v3rpc/rpctypes/error.go`, and `runtime/errors.go` of grpc-gateway v2.

use crate::b64;
use crate::raft_bridge::test_doubles::RecordingBridge;
use crate::routes::{create_router, create_router_with_bridge, decisions, Rule};
use crate::store::KvStore;
use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use proptest::prelude::*;
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashSet};
use std::pin::Pin;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tokio_stream::StreamExt;
use tower::ServiceExt;

// ── What etcd answers ─────────────────────────────────────────────────────

/// HTTP status, gRPC code and text.
type Refusal = (u16, u64, &'static str);

const USER_EMPTY: Refusal = (400, 3, "etcdserver: user name is empty");
const DENIED: Refusal = (403, 7, "etcdserver: permission denied");
const BAD_TOKEN: Refusal = (401, 16, "etcdserver: invalid auth token");
const NOT_ENABLED: Refusal = (400, 9, "etcdserver: authentication is not enabled");
const NOT_SIGNED_IN: Refusal = (
    400,
    3,
    "etcdserver: authentication failed, invalid user ID or password",
);
const BAD_MGMT: Refusal = (400, 3, "etcdserver: invalid auth management");
const NO_ROOT_USER: Refusal = (400, 9, "etcdserver: root user does not exist");
const NO_ROOT_ROLE: Refusal = (400, 9, "etcdserver: root user does not have root role");
const USER_EXISTS: Refusal = (400, 9, "etcdserver: user name already exists");
const NO_USER: Refusal = (400, 9, "etcdserver: user name not found");
const ROLE_EXISTS: Refusal = (400, 9, "etcdserver: role name already exists");
const NO_ROLE: Refusal = (400, 9, "etcdserver: role name not found");
const ROLE_EMPTY: Refusal = (400, 3, "etcdserver: role name is empty");
const ROLE_NOT_GRANTED: Refusal = (400, 9, "etcdserver: role is not granted to the user");
const PERM_NOT_GRANTED: Refusal = (400, 9, "etcdserver: permission is not granted to the role");
const LEASE_EXISTS: Refusal = (400, 9, "etcdserver: lease already exists");
const NO_LEASE: Refusal = (404, 5, "etcdserver: requested lease not found");

type Answer = (StatusCode, Value);

#[track_caller]
fn refused(answer: Answer, want: Refusal) {
    let (status, body) = answer;
    assert_eq!(
        (status.as_u16(), &body["code"], &body["message"]),
        (want.0, &json!(want.1), &json!(want.2)),
        "{body}"
    );
}

#[track_caller]
fn ok(answer: Answer) -> Value {
    assert_eq!(answer.0, StatusCode::OK, "{}", answer.1);
    answer.1
}

// ── A server and the people at it ─────────────────────────────────────────

const NOBODY: &str = "";

#[derive(Clone)]
struct Server(Arc<KvStore>);

fn b(text: &str) -> String {
    b64::encode(text.as_bytes())
}

/// `key` or, with an `end`, the keys from `key` to `end`.
fn keys(key: &str, end: &str) -> Value {
    if end.is_empty() {
        json!({ "key": b(key) })
    } else {
        json!({ "key": b(key), "range_end": b(end) })
    }
}

impl Server {
    fn new() -> Self {
        Server(Arc::new(KvStore::new()))
    }

    /// As `setupAuthStore` of store_test.go: `root` and `foo` (password `bar`)
    /// with the empty role `role-test`, which `foo` has here from the start.
    async fn guarded() -> Self {
        let server = Self::new();
        server.add_user(NOBODY, "root", "root", "root").await;
        ok(server.admin(NOBODY, "enable", json!({})).await);
        let root = server.root().await;
        server.add_user(&root, "foo", "bar", "role-test").await;
        server
    }

    async fn send(&self, token: &str, method: &str, path: &str, body: Value) -> Answer {
        let mut request = Request::builder()
            .method(method)
            .uri(format!("/api/etcd/{path}"))
            .header("content-type", "application/json");
        if token != NOBODY {
            request = request.header("Authorization", token);
        }
        self.request(request.body(Body::from(body.to_string())).unwrap())
            .await
    }

    async fn request(&self, request: Request<Body>) -> Answer {
        let response = create_router(self.0.clone())
            .oneshot(request)
            .await
            .unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::String(text));
        (status, body)
    }

    async fn post(&self, token: &str, path: &str, body: Value) -> Answer {
        self.send(token, "POST", &format!("v3/{path}"), body).await
    }

    async fn admin(&self, token: &str, path: &str, body: Value) -> Answer {
        self.post(token, &format!("auth/{path}"), body).await
    }

    async fn sign_in(&self, name: &str, password: &str) -> Answer {
        let body = json!({"name": name, "password": password});
        self.admin(NOBODY, "authenticate", body).await
    }

    async fn token(&self, name: &str, password: &str) -> String {
        let answer = ok(self.sign_in(name, password).await);
        answer["token"].as_str().unwrap().to_string()
    }

    async fn root(&self) -> String {
        self.token("root", "root").await
    }

    async fn foo(&self) -> String {
        self.token("foo", "bar").await
    }

    /// A user with a role of their own, which has no permissions yet.
    async fn add_user(&self, token: &str, name: &str, password: &str, role: &str) {
        let user = json!({"name": name, "password": password});
        ok(self.admin(token, "user/add", user).await);
        ok(self.admin(token, "role/add", json!({ "name": role })).await);
        let grant = json!({"user": name, "role": role});
        ok(self.admin(token, "user/grant", grant).await);
    }

    async fn grant(&self, token: &str, role: &str, kind: &str, key: &str, end: &str) -> Answer {
        let mut perm = keys(key, end);
        perm["permType"] = json!(kind);
        self.admin(token, "role/grant", json!({"name": role, "perm": perm}))
            .await
    }

    async fn revoke(&self, token: &str, role: &str, key: &str, end: &str) -> Answer {
        let mut body = keys(key, end);
        body["role"] = json!(role);
        self.admin(token, "role/revoke", body).await
    }

    async fn put(&self, token: &str, key: &str) -> Answer {
        let body = json!({"key": b(key), "value": b("v")});
        self.post(token, "kv/put", body).await
    }

    async fn put_with_lease(&self, token: &str, key: &str, lease: i64) -> Answer {
        let body = json!({"key": b(key), "value": b("v"), "lease": lease});
        self.post(token, "kv/put", body).await
    }

    async fn get(&self, token: &str, key: &str, end: &str) -> Answer {
        self.post(token, "kv/range", keys(key, end)).await
    }

    async fn delete(&self, token: &str, key: &str, end: &str) -> Answer {
        self.post(token, "kv/deleterange", keys(key, end)).await
    }

    async fn lease(&self, token: &str) -> i64 {
        let lease = ok(self.post(token, "lease/grant", json!({"TTL": 90})).await);
        lease["ID"].as_i64().unwrap()
    }

    async fn on_lease(&self, token: &str, what: &str, id: i64) -> Answer {
        let body = json!({"ID": id, "keys": true});
        self.post(token, &format!("lease/{what}"), body).await
    }

    async fn leases(&self, token: &str) -> Answer {
        self.send(token, "GET", "v3/lease/leases", json!({})).await
    }

    fn holds(&self, key: &str) -> bool {
        self.0
            .snapshot_sender_iter_keys()
            .contains(&key.as_bytes().to_vec())
    }
}

// ── server/auth/store_test.go ─────────────────────────────────────────────

/// `AuthEnable` in store.go: a root user with the root role, or nobody could
/// administer the server.
#[tokio::test]
async fn enabling_needs_a_root_user_with_the_root_role() {
    let server = Server::new();
    let enable = || server.admin(NOBODY, "enable", json!({}));
    refused(enable().await, NO_ROOT_USER);
    let user = json!({"name": "root", "password": "root"});
    ok(server.admin(NOBODY, "user/add", user).await);
    refused(enable().await, NO_ROOT_ROLE);
    // The root role is granted without having been added.
    let grant = json!({"user": "root", "role": "root"});
    ok(server.admin(NOBODY, "user/grant", grant).await);
    ok(server.put(NOBODY, "k").await);
    ok(enable().await);
    refused(server.put(NOBODY, "k").await, USER_EMPTY);
    // Again is no error: "authentication is already enabled; ignored".
    let root = server.root().await;
    ok(server.admin(&root, "enable", json!({})).await);
    refused(enable().await, USER_EMPTY);
}

/// `TestAuthDisable` and `TestV3AuthTokenWithDisable`.
#[tokio::test]
async fn disabling_opens_the_server_and_ends_the_tokens() {
    let server = Server::guarded().await;
    let (root, foo) = (server.root().await, server.foo().await);
    refused(server.admin(NOBODY, "disable", json!({})).await, USER_EMPTY);
    refused(server.admin(&foo, "disable", json!({})).await, DENIED);
    ok(server.admin(&root, "disable", json!({})).await);
    ok(server.admin(NOBODY, "disable", json!({})).await);
    ok(server.put(NOBODY, "k").await);
    // A token that is worth nothing does no harm while nobody asks for one.
    ok(server.put(&foo, "k").await);
    ok(server.admin(NOBODY, "enable", json!({})).await);
    refused(server.put(&root, "k").await, BAD_TOKEN);
    ok(server.put(&server.root().await, "k").await);
}

/// `TestUserAdd`, `TestUserDelete`, `TestListUsers`, `TestGetUser`.
#[tokio::test]
async fn users_are_added_and_deleted_as_etcd_does_it() {
    let server = Server::guarded().await;
    let root = server.root().await;
    let add = |name: &str| json!({"name": name, "password": "p"});
    refused(
        server.admin(&root, "user/add", add("foo")).await,
        USER_EXISTS,
    );
    refused(server.admin(&root, "user/add", add("")).await, USER_EMPTY);
    let list = ok(server.admin(&root, "user/list", json!({})).await);
    assert_eq!(list["users"], json!(["foo", "root"]));
    let named = json!({"name": "foo"});
    let foo = ok(server.admin(&root, "user/get", named.clone()).await);
    assert_eq!(foo["roles"], json!(["role-test"]));
    ok(server.admin(&root, "user/delete", named.clone()).await);
    refused(
        server.admin(&root, "user/delete", named.clone()).await,
        NO_USER,
    );
    refused(server.admin(&root, "user/get", named).await, NO_USER);
    let password = json!({"name": "foo", "password": "p"});
    refused(
        server.admin(&root, "user/changepw", password).await,
        NO_USER,
    );
}

/// `TestRoleAdd`, `TestUserGrant`, `TestRolesOrder`, `TestUserRevokePermission`,
/// `TestRoleDelete`.
#[tokio::test]
async fn roles_are_added_granted_and_deleted_as_etcd_does_it() {
    let server = Server::guarded().await;
    let root = server.root().await;
    let role = |name: &str| json!({ "name": name });
    refused(
        server.admin(&root, "role/add", role("role-test")).await,
        ROLE_EXISTS,
    );
    refused(server.admin(&root, "role/add", role("")).await, ROLE_EMPTY);
    for name in ["z", "a"] {
        ok(server.admin(&root, "role/add", role(name)).await);
        let grant = json!({"user": "foo", "role": name});
        ok(server.admin(&root, "user/grant", grant.clone()).await);
        ok(server.admin(&root, "user/grant", grant).await);
    }
    let foo = || server.admin(&root, "user/get", json!({"name": "foo"}));
    assert_eq!(ok(foo().await)["roles"], json!(["a", "role-test", "z"]));

    let grant = |user: &str, role: &str| json!({"user": user, "role": role});
    refused(
        server.admin(&root, "user/grant", grant("no", "no")).await,
        NO_USER,
    );
    refused(
        server.admin(&root, "user/grant", grant("foo", "no")).await,
        NO_ROLE,
    );

    let revoke = json!({"name": "foo", "role": "z"});
    ok(server.admin(&root, "user/revoke", revoke.clone()).await);
    refused(
        server.admin(&root, "user/revoke", revoke).await,
        ROLE_NOT_GRANTED,
    );

    // The role goes, and goes from its users: one of the same name that is
    // added later is another one.
    let gone = json!({"role": "a"});
    ok(server.admin(&root, "role/delete", gone.clone()).await);
    refused(
        server.admin(&root, "role/delete", gone.clone()).await,
        NO_ROLE,
    );
    refused(server.admin(&root, "role/get", gone).await, NO_ROLE);
    ok(server.admin(&root, "role/add", role("a")).await);
    assert_eq!(ok(foo().await)["roles"], json!(["role-test"]));
}

/// `TestRoleGrantPermission`, `TestRootRoleGrantPermission`,
/// `TestRoleRevokePermission`. Keys are base-64 text, as everywhere.
#[tokio::test]
async fn permissions_are_granted_and_revoked_as_etcd_does_it() {
    let server = Server::guarded().await;
    let root = server.root().await;
    let get = |role: &'static str| server.admin(&root, "role/get", json!({ "role": role }));
    ok(server
        .grant(&root, "role-test", "WRITE", "Keys", "RangeEnd")
        .await);
    ok(server
        .grant(&root, "role-test", "READ", "Keys", "RangeEnd")
        .await);
    let perm = json!([{"perm_type": "Read", "key": b("Keys"), "range_end": b("RangeEnd")}]);
    assert_eq!(ok(get("role-test").await)["perm"], perm);
    refused(server.grant(&root, "no", "READ", "k", "").await, NO_ROLE);

    ok(server.revoke(&root, "role-test", "Keys", "RangeEnd").await);
    assert_eq!(ok(get("role-test").await)["perm"], json!([]));
    let again = server.revoke(&root, "role-test", "Keys", "RangeEnd").await;
    refused(again, PERM_NOT_GRANTED);
    refused(server.revoke(&root, "no", "k", "").await, NO_ROLE);

    // Whatever is granted to the root role, it has every permission.
    ok(server
        .grant(&root, "root", "WRITE", "Keys", "RangeEnd")
        .await);
    let all = json!([{"perm_type": "Readwrite", "key": "", "range_end": b("\0")}]);
    assert_eq!(ok(get("root").await)["perm"], all);
}

/// `TestRoleGrantInvalidPermission` and `TestRangeCheck`.
#[tokio::test]
async fn a_permission_is_for_a_key_or_a_range_that_can_be() {
    let server = Server::guarded().await;
    let root = server.root().await;
    for (key, end, valid) in [
        ("a", "", true),
        ("a", "b", true),
        ("a", "a", false),
        ("b", "a", false),
        ("", "a", false),
        ("", "", false),
        ("", "\0", false),
        ("\0", "", true),
        ("a", "\0", true),
        ("\0", "\0", true),
    ] {
        let answer = server.grant(&root, "role-test", "READ", key, end).await;
        if valid {
            ok(answer);
        } else {
            refused(answer, BAD_MGMT);
        }
    }
}

/// `TestCheckPassword`: the same answer whether the user or the password is
/// wrong.
#[tokio::test]
async fn a_sign_in_needs_the_right_name_and_password() {
    let server = Server::new();
    refused(server.sign_in("foo", "bar").await, NOT_ENABLED);
    let server = Server::guarded().await;
    refused(server.sign_in("foo-test", "bar").await, NOT_SIGNED_IN);
    refused(server.sign_in("foo", "").await, NOT_SIGNED_IN);
    refused(server.sign_in("foo", "baz").await, NOT_SIGNED_IN);
    assert_eq!(
        server.sign_in("foo", "baz").await,
        server.sign_in("nobody", "baz").await
    );
    ok(server.sign_in("foo", "bar").await);
}

/// The time does not tell either whether there is such a user.
#[tokio::test]
async fn a_sign_in_takes_its_time_for_a_name_that_is_not_there() {
    let server = Server::guarded().await;
    let median = |name: &str| {
        let request = crate::models::AuthenticateRequest {
            name: name.into(),
            password: "wrong".into(),
        };
        let mut times: Vec<_> = (0..21)
            .map(|_| {
                let start = std::time::Instant::now();
                assert!(server.0.authenticate(&request).is_err());
                start.elapsed()
            })
            .collect();
        times.sort();
        times[10]
    };
    // Without the hashing it would be a hundredth.
    assert!(median("nobody") * 5 > median("foo"));
}

/// bcrypt reads 72 bytes; Go's refuses to hash a password that is longer.
#[tokio::test]
async fn a_password_is_not_cut_short() {
    let server = Server::guarded().await;
    let root = server.root().await;
    let (fits, long) = ("p".repeat(71), "p".repeat(73));
    let body = |name: &str, password: &str| json!({"name": name, "password": password});
    let (status, _) = server.admin(&root, "user/add", body("u", &long)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = server
        .admin(&root, "user/changepw", body("foo", &long))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    ok(server.admin(&root, "user/add", body("u", &fits)).await);
    ok(server.sign_in("u", &fits).await);
    ok(server.sign_in("foo", "bar").await);
}

/// `TestUserChangePassword`; `invalidateUser` in store.go.
#[tokio::test]
async fn a_token_ends_with_the_password_and_with_the_user() {
    let server = Server::guarded().await;
    let (root, foo) = (server.root().await, server.foo().await);
    ok(server.grant(&root, "role-test", "READWRITE", "k", "").await);
    ok(server.put(&foo, "k").await);
    let password = json!({"name": "foo", "password": "baz"});
    ok(server.admin(&root, "user/changepw", password).await);
    refused(server.put(&foo, "k").await, BAD_TOKEN);
    refused(server.sign_in("foo", "bar").await, NOT_SIGNED_IN);
    let foo = server.token("foo", "baz").await;
    ok(server.put(&foo, "k").await);

    ok(server
        .admin(&root, "user/delete", json!({"name": "foo"}))
        .await);
    refused(server.put(&foo, "k").await, BAD_TOKEN);
    // Another user of that name does not bring it back.
    let user = json!({"name": "foo", "password": "baz"});
    ok(server.admin(&root, "user/add", user).await);
    refused(server.put(&foo, "k").await, BAD_TOKEN);
    ok(server.put(&root, "k").await);
}

/// `TestAuthInfoFromCtx`, and the names etcd's gateway takes a token under
/// (`rpctypes/metadatafields.go`).
#[tokio::test]
async fn a_token_is_read_from_the_headers_of_etcds_gateway() {
    let server = Server::guarded().await;
    let root = server.root().await;
    let put = |headers: &[(&str, &str)]| {
        let mut request = Request::post("/api/etcd/v3/kv/put");
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let body = json!({"key": b("k")}).to_string();
        let request = request.header("content-type", "application/json");
        server.request(request.body(Body::from(body)).unwrap())
    };
    let bearer = format!("Bearer {root}");
    refused(put(&[]).await, USER_EMPTY);
    refused(put(&[("Authorization", "")]).await, BAD_TOKEN);
    refused(put(&[("Authorization", "not a token")]).await, BAD_TOKEN);
    refused(put(&[("Authorization", "root")]).await, BAD_TOKEN);
    ok(put(&[("Authorization", &root)]).await);
    ok(put(&[("Authorization", &bearer)]).await);
    ok(put(&[("Grpc-Metadata-Token", &root)]).await);
    // `token` comes first, so that another service can have the other header.
    ok(put(&[("Authorization", "other"), ("Grpc-Metadata-Token", &root)]).await);
    refused(
        put(&[("Authorization", &root), ("Grpc-Metadata-Token", "x")]).await,
        BAD_TOKEN,
    );
}

/// `TestIsAdminPermitted` and `TestAuthTestInvalidMgmt`.
#[tokio::test]
async fn what_administers_is_the_root_role_and_it_stays() {
    let server = Server::guarded().await;
    let (root, foo) = (server.root().await, server.foo().await);
    let list = |token: String| {
        let server = server.clone();
        async move { server.admin(&token, "user/list", json!({})).await }
    };
    refused(list(foo.clone()).await, DENIED);
    let grant = json!({"user": "foo", "role": "root"});
    ok(server.admin(&root, "user/grant", grant).await);
    ok(list(foo.clone()).await);
    ok(server.put(&foo, "any").await);
    let revoke = json!({"name": "foo", "role": "root"});
    ok(server.admin(&foo, "user/revoke", revoke).await);
    refused(list(foo.clone()).await, DENIED);
    refused(server.put(&foo, "any").await, DENIED);

    for (path, body) in [
        ("user/delete", json!({"name": "root"})),
        ("user/revoke", json!({"name": "root", "role": "root"})),
        ("role/delete", json!({"role": "root"})),
    ] {
        refused(server.admin(&root, path, body).await, BAD_MGMT);
    }
    ok(server.admin(&root, "disable", json!({})).await);
    ok(server
        .admin(NOBODY, "user/delete", json!({"name": "root"}))
        .await);
}

// ── server/auth/range_perm_cache_test.go ──────────────────────────────────

async fn may_read(perms: &[(&str, &str)], key: &str, end: &str) -> bool {
    let server = Server::guarded().await;
    let (root, foo) = (server.root().await, server.foo().await);
    for (key, end) in perms {
        ok(server.grant(&root, "role-test", "READ", key, end).await);
    }
    let answer = server.get(&foo, key, end).await;
    if answer.0 != StatusCode::OK {
        refused(answer, DENIED);
        return false;
    }
    true
}

/// `TestRangePermission`: an end of `\0` is none.
#[tokio::test]
async fn a_range_is_permitted_where_permissions_cover_it_without_a_gap() {
    for (perms, key, end, want) in [
        (&[("a", "c"), ("x", "z")][..], "a", "z", false),
        (&[("a", "f"), ("c", "d"), ("f", "z")], "a", "z", true),
        (&[("a", "d"), ("a", "b"), ("c", "f")], "a", "f", true),
        (&[("a", "d"), ("a", "b"), ("c", "f")], "a", "\0", false),
        (&[("a", "\0")], "a", "\0", true),
        (&[("\0", "\0")], "a", "\0", true),
        (&[("\0", "\0")], "\0", "\0", true),
        // A key is the range up to the next key there can be.
        (&[("a", ""), ("a\0", "b")], "a", "b", true),
        (&[("a", ""), ("b", "c")], "a", "c", false),
        (&[("a", "")], "a", "b", false),
        (&[("a", "b")], "a", "a\0", true),
    ] {
        assert_eq!(
            may_read(perms, key, end).await,
            want,
            "{perms:?} {key} {end}"
        );
    }
}

/// `TestKeyPermission`.
#[tokio::test]
async fn a_key_is_permitted_where_a_permission_has_it() {
    for (perms, key, want) in [
        (&[("a", "c"), ("x", "z")][..], "f", false),
        (&[("a", "f"), ("c", "d"), ("f", "z")], "b", true),
        (&[("a", "d"), ("a", "b"), ("c", "f")], "d", true),
        (&[("a", "d"), ("a", "b"), ("c", "f")], "f", false),
        (&[("a", "d"), ("a", "b"), ("c", "\0")], "f", true),
        (&[("a", "d"), ("a", "b"), ("\0", "\0")], "f", true),
        (&[("f", "")], "f", true),
        (&[("f", "")], "fa", false),
    ] {
        assert_eq!(may_read(perms, key, "").await, want, "{perms:?} {key}");
    }
}

// ── tests/common/auth_test.go ─────────────────────────────────────────────

/// `TestAuthRoleUpdate`, `TestAuthWriteKey`, `TestAuthRoleRevokeDuringOps`: a
/// change of the roles counts for the tokens there are.
#[tokio::test]
async fn a_change_of_the_roles_counts_at_once() {
    let server = Server::guarded().await;
    let (root, foo) = (server.root().await, server.foo().await);
    refused(server.put(&foo, "hoo").await, DENIED);
    ok(server
        .grant(&root, "role-test", "READWRITE", "hoo", "")
        .await);
    ok(server.put(&foo, "hoo").await);
    ok(server.revoke(&root, "role-test", "hoo", "").await);
    refused(server.put(&foo, "hoo").await, DENIED);
    refused(server.get(&foo, "hoo", "").await, DENIED);
    ok(server.grant(&root, "role-test", "WRITE", "hoo", "").await);
    ok(server.put(&foo, "hoo").await);
    refused(server.get(&foo, "hoo", "").await, DENIED);
    ok(server
        .admin(&root, "role/delete", json!({"role": "role-test"}))
        .await);
    refused(server.put(&foo, "hoo").await, DENIED);
}

/// `TestAuthPrefixPerm` and `authTestFromKeyPerm`.
#[tokio::test]
async fn prefixes_and_ranges_without_an_end() {
    let server = Server::guarded().await;
    let (root, foo) = (server.root().await, server.foo().await);
    ok(server
        .grant(&root, "role-test", "READWRITE", "/pre/", "/pre0")
        .await);
    ok(server.put(&foo, "/pre/1").await);
    ok(server.get(&foo, "/pre/", "/pre0").await);
    ok(server.delete(&foo, "/pre/", "/pre0").await);
    refused(server.put(&foo, "/pre0").await, DENIED);
    refused(server.get(&foo, "/pre/", "/pre1").await, DENIED);
    refused(server.get(&foo, "/pre/", "\0").await, DENIED);
    refused(server.delete(&foo, "/pre/", "\0").await, DENIED);
    refused(server.get(&foo, "/pr", "/pre0").await, DENIED);

    ok(server
        .grant(&root, "role-test", "READWRITE", "z", "\0")
        .await);
    for key in ["z", "z1", "\u{ffff}", "\u{10ffff}\u{10ffff}"] {
        ok(server.put(&foo, key).await);
    }
    ok(server.get(&foo, "z", "\0").await);
    refused(server.put(&foo, "x").await, DENIED);
    ok(server.revoke(&root, "role-test", "z", "\0").await);
    refused(server.put(&foo, "z1").await, DENIED);

    ok(server
        .grant(&root, "role-test", "READWRITE", "\0", "\0")
        .await);
    ok(server.get(&foo, "\0", "\0").await);
    ok(server.put(&foo, "x").await);
}

/// The end of the prefix `п` is `d0 c0`, which is no text.
#[tokio::test]
async fn the_end_of_a_permission_may_be_no_text() {
    let server = Server::guarded().await;
    let (root, foo) = (server.root().await, server.foo().await);
    let end = b64::encode(&[0xd0, 0xc0]);
    let perm = json!({"permType": "READ", "key": b("п"), "rangeEnd": end});
    let grant = json!({"name": "role-test", "perm": perm});
    ok(server.admin(&root, "role/grant", grant).await);
    ok(server.get(&foo, "пп", "").await);
    refused(server.get(&foo, "р", "").await, DENIED);
    let range = json!({"key": b("п"), "range_end": end});
    ok(server.post(&foo, "kv/range", range).await);
    let revoke = json!({"role": "role-test", "key": b("п"), "rangeEnd": end});
    ok(server.admin(&root, "role/revoke", revoke).await);
    refused(server.get(&foo, "пп", "").await, DENIED);
}

/// `apply_auth.go`: what was there before is something to read.
#[tokio::test]
async fn to_see_what_was_there_needs_to_read() {
    let server = Server::guarded().await;
    let (root, foo) = (server.root().await, server.foo().await);
    ok(server.grant(&root, "role-test", "WRITE", "k", "l").await);
    ok(server.put(&foo, "k").await);
    let put = json!({"key": b("k"), "prev_kv": true});
    refused(server.post(&foo, "kv/put", put.clone()).await, DENIED);
    let delete = json!({"key": b("k"), "range_end": b("l"), "prev_kv": true});
    refused(
        server.post(&foo, "kv/deleterange", delete.clone()).await,
        DENIED,
    );
    assert!(server.holds("k"));
    ok(server
        .grant(&root, "role-test", "READWRITE", "k", "l")
        .await);
    ok(server.post(&foo, "kv/put", put).await);
    ok(server.post(&foo, "kv/deleterange", delete).await);
    assert!(!server.holds("k"));
}

/// `TestAuthTxn`: `c` may be compared, `s` and `f` be written and read.
#[tokio::test]
async fn a_transaction_is_permitted_as_a_whole() {
    let server = Server::guarded().await;
    let (root, foo) = (server.root().await, server.foo().await);
    for (kind, key) in [("READ", "c"), ("READWRITE", "s"), ("READWRITE", "f")] {
        ok(server.grant(&root, "role-test", kind, key, "").await);
    }
    for key in ["c", "x"] {
        ok(server.put(&root, key).await);
    }
    let compare = |key: &str| json!({"key": b(key), "target": "Version", "version": 1});
    let put = |key: &str| json!({"Put": {"key": b(key), "value": b("new")}});
    let get = |key: &str| json!({"Range": {"key": b(key)}});
    let delete = |key: &str, end: &str| json!({ "DeleteRange": keys(key, end) });
    let txn = |c: Value, s: Vec<Value>, f: Vec<Value>| json!({"compare": [c], "success": s, "failure": f});

    let before = server.0.current_revision();
    for request in [
        txn(compare("x"), vec![put("s")], vec![put("f")]),
        txn(compare("c"), vec![put("s"), put("x")], vec![put("f")]),
        // The branch that is not taken counts as well.
        txn(compare("c"), vec![put("s")], vec![put("x")]),
        txn(compare("c"), vec![put("s")], vec![get("x")]),
        txn(compare("c"), vec![put("s"), get("x")], vec![]),
        txn(compare("c"), vec![put("s"), delete("x", "")], vec![]),
        txn(compare("c"), vec![put("s"), delete("t", "z")], vec![]),
        txn(compare("c"), vec![put("s"), put("c")], vec![]),
    ] {
        refused(server.post(&foo, "kv/txn", request.clone()).await, DENIED);
        refused(server.post(NOBODY, "kv/txn", request).await, USER_EMPTY);
    }
    assert_eq!(server.0.current_revision(), before, "nothing is done");
    assert!(!server.holds("s") && server.holds("x"));

    let request = txn(compare("c"), vec![put("s"), get("f")], vec![put("f")]);
    let answer = ok(server.post(&foo, "kv/txn", request).await);
    assert_eq!(answer["succeeded"], true);
    assert!(server.holds("s") && !server.holds("f"));
}

/// `TestV3AuthNestedTxnPermissionDenied`.
#[tokio::test]
async fn a_transaction_in_a_transaction_needs_its_permissions_too() {
    let server = Server::guarded().await;
    let (root, foo) = (server.root().await, server.foo().await);
    ok(server
        .grant(&root, "role-test", "READWRITE", "foo", "zoo")
        .await);
    ok(server.put(&root, "boo").await);
    ok(server.put(&root, "goo").await);
    let nested = |key: &str| {
        let delete = json!({"request_delete_range": {"key": b(key)}});
        let inner = json!({"request_txn": {"success": [delete]}});
        json!({"success": [{"request_txn": {"success": [inner]}}]})
    };
    refused(server.post(&foo, "kv/txn", nested("boo")).await, DENIED);
    assert!(server.holds("boo"));
    ok(server.post(&foo, "kv/txn", nested("goo")).await);
    assert!(!server.holds("goo"));
}

// ── Leases ────────────────────────────────────────────────────────────────

/// `TestAuthLeaseKeepAlive`, `TestV3AuthWithLeaseRenew`,
/// `TestV3AuthWithLeaseAttach`, `TestAuthLeaseRevoke`,
/// `TestAuthLeaseTimeToLive`, `TestAuthLeaseLeases`.
#[tokio::test]
async fn a_lease_is_for_those_who_may_write_its_keys() {
    let server = Server::guarded().await;
    let (root, foo) = (server.root().await, server.foo().await);
    ok(server
        .grant(&root, "role-test", "READWRITE", "k1", "k3")
        .await);

    // Whoever has signed in may have a lease.
    let grant = json!({"TTL": 90});
    refused(server.post(NOBODY, "lease/grant", grant).await, USER_EMPTY);
    let shared = server.lease(&foo).await;
    ok(server.put_with_lease(&foo, "k1", shared).await);
    for what in ["keepalive", "timetolive", "revoke"] {
        refused(server.on_lease(NOBODY, what, shared).await, USER_EMPTY);
    }
    refused(server.leases(NOBODY).await, USER_EMPTY);
    ok(server.leases(&foo).await);
    ok(server.on_lease(&foo, "keepalive", shared).await);
    let ttl = ok(server.on_lease(&foo, "timetolive", shared).await);
    assert_eq!(ttl["keys"], json!([b"k1"]));

    ok(server.put_with_lease(&root, "k3", shared).await);
    for what in ["keepalive", "timetolive", "revoke"] {
        refused(server.on_lease(&foo, what, shared).await, DENIED);
    }
    refused(server.leases(&foo).await, DENIED);
    // Without the keys it is no secret how long a lease has.
    ok(server
        .post(&foo, "lease/timetolive", json!({"ID": shared}))
        .await);
    // Nor does a key go to a lease the user could not revoke.
    refused(server.put_with_lease(&foo, "k2", shared).await, DENIED);
    let put = json!({"Put": {"key": b("k2"), "lease": shared}});
    let txn = json!({ "success": [put] });
    refused(server.post(&foo, "kv/txn", txn).await, DENIED);
    assert!(!server.holds("k2"));

    ok(server.on_lease(&root, "revoke", shared).await);
    assert!(!server.holds("k1") && !server.holds("k3"));
    let own = server.lease(&foo).await;
    ok(server.put_with_lease(&foo, "k2", own).await);
    ok(server.on_lease(&foo, "revoke", own).await);
    assert!(!server.holds("k2"));
}

/// `lessor.Grant` and `txn.Put`: `ErrLeaseExists`, `ErrLeaseNotFound`.
#[tokio::test]
async fn a_lease_is_granted_once_and_has_to_be_there() {
    let server = Server::new();
    let seven = json!({"TTL": 90, "ID": 7});
    ok(server.post(NOBODY, "lease/grant", seven.clone()).await);
    ok(server.put_with_lease(NOBODY, "k", 7).await);
    refused(
        server.post(NOBODY, "lease/grant", seven).await,
        LEASE_EXISTS,
    );
    refused(server.put_with_lease(NOBODY, "other", 8).await, NO_LEASE);
    let puts = json!([{"Put": {"key": b("a")}}, {"Put": {"key": b("b"), "lease": 8}}]);
    let txn = json!({ "success": puts });
    refused(server.post(NOBODY, "kv/txn", txn).await, NO_LEASE);
    assert!(!server.holds("a") && !server.holds("other"));
    ok(server.on_lease(NOBODY, "revoke", 7).await);
    assert!(!server.holds("k"));
    // An ID the server chooses is not one that is taken.
    for id in 1..20 {
        let taken = json!({"TTL": 90, "ID": id});
        let _ = server.post(NOBODY, "lease/grant", taken).await;
    }
    assert!(server.lease(NOBODY).await >= 20);
}

// ── What only root may do, and what each may see of themselves ────────────

/// `TestAuthUserGet`, `TestAuthRoleGet`, `TestAuthRoleList`.
#[tokio::test]
async fn users_may_look_at_themselves_and_their_roles() {
    let server = Server::guarded().await;
    let (root, foo) = (server.root().await, server.foo().await);
    ok(server
        .admin(&root, "role/add", json!({"name": "other"}))
        .await);
    for (path, body, want) in [
        ("user/get", json!({"name": "foo"}), None),
        ("user/get", json!({"name": "root"}), Some(DENIED)),
        ("user/get", json!({"name": "nobody"}), Some(DENIED)),
        ("role/get", json!({"role": "role-test"}), None),
        ("role/get", json!({"role": "other"}), Some(DENIED)),
        ("role/get", json!({"role": "nothing"}), Some(DENIED)),
        ("user/list", json!({}), Some(DENIED)),
        ("role/list", json!({}), Some(DENIED)),
    ] {
        let answer = server.admin(&foo, path, body.clone()).await;
        match want {
            None => drop(ok(answer)),
            Some(want) => refused(answer, want),
        }
        refused(server.admin(NOBODY, path, body).await, USER_EMPTY);
    }
}

/// `TestAuthAlarm`: anyone who has signed in sees the alarms, root ends them.
#[tokio::test]
async fn alarms_are_seen_by_users_and_ended_by_root() {
    let server = Server::guarded().await;
    let (root, foo) = (server.root().await, server.foo().await);
    let alarm = |action: &str| json!({"action": action, "member_id": 1, "alarm": "Nospace"});
    let path = "maintenance/alarm";
    ok(server.post(&root, path, alarm("Activate")).await);
    refused(server.post(NOBODY, path, alarm("Get")).await, USER_EMPTY);
    let seen = ok(server.post(&foo, path, alarm("Get")).await);
    assert_eq!(seen["alarms"].as_array().unwrap().len(), 1);
    refused(server.post(&foo, path, alarm("Deactivate")).await, DENIED);
    refused(server.post(&foo, path, alarm("Activate")).await, DENIED);
    ok(server.post(&root, path, alarm("Deactivate")).await);
}

/// `authMaintenanceServer.Status`: how the server is, for everyone who has
/// signed in.
#[tokio::test]
async fn the_status_is_for_users() {
    let server = Server::guarded().await;
    let foo = server.foo().await;
    for (method, path) in [("GET", "status"), ("POST", "v3/maintenance/status")] {
        let ask = |token| server.send(token, method, path, json!({}));
        refused(ask(NOBODY).await, USER_EMPTY);
        ok(ask(&foo).await);
    }
}

/// `TestAuthMemberList`: the members are for everyone who has signed in.
#[tokio::test]
async fn members_are_listed_for_users_and_changed_by_root() {
    let server = Server::guarded().await;
    let (root, foo) = (server.root().await, server.foo().await);
    refused(
        server.post(NOBODY, "cluster/member/list", json!({})).await,
        USER_EMPTY,
    );
    ok(server.post(&foo, "cluster/member/list", json!({})).await);
    let add = json!({"peerURLs": ["http://192.0.2.1:2380"]});
    refused(
        server.post(&foo, "cluster/member/add", add.clone()).await,
        DENIED,
    );
    ok(server.post(&root, "cluster/member/add", add).await);
    assert_eq!(server.0.member_list().members.len(), 2);
}

// ── Watches ───────────────────────────────────────────────────────────────

type Events = std::pin::Pin<Box<dyn tokio_stream::Stream<Item = String> + Send>>;

impl Server {
    /// Opens the stream of `query`; what comes is the text of its events.
    async fn stream(&self, token: &str, query: &str) -> Result<Events, Answer> {
        let mut request = Request::get(format!("/api/etcd/v3/watch/stream{query}"));
        if token != NOBODY {
            request = request.header("Authorization", token);
        }
        let request = request.body(Body::empty()).unwrap();
        let response = create_router(self.0.clone())
            .oneshot(request)
            .await
            .unwrap();
        let status = response.status();
        if status != StatusCode::OK {
            let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
            return Err((status, serde_json::from_slice(&bytes).unwrap_or_default()));
        }
        let data = response.into_body().into_data_stream();
        Ok(Box::pin(data.map(|chunk| {
            String::from_utf8(chunk.unwrap().to_vec()).unwrap()
        })))
    }

    async fn watch(&self, token: &str, key: &str, end: &str) -> Events {
        let made = ok(self.post(token, "watch", keys(key, end)).await);
        let id = made["watch_id"].as_i64().unwrap();
        self.stream(token, &format!("?watch_id={id}"))
            .await
            .unwrap_or_else(|(status, body)| panic!("{status} {body}"))
    }
}

async fn next(events: &mut Events) -> Option<String> {
    tokio::time::timeout(Duration::from_secs(5), events.next())
        .await
        .expect("an event or the end of the watch")
}

/// The value of a key as the event has it: the list of its bytes.
fn bytes(text: &str) -> String {
    serde_json::to_string(text.as_bytes()).unwrap()
}

/// The last thing a watch says when it ends for want of a permission.
#[track_caller]
fn is_canceled(event: Option<String>, reason: &str) {
    let event = event.expect("the reason");
    assert!(event.contains("event: canceled"), "{event}");
    assert!(event.contains(reason), "{event}");
}

/// `isWatchPermitted` in watch.go, `authTestWatch`.
#[tokio::test]
async fn a_watch_needs_to_read_its_range() {
    let server = Server::guarded().await;
    let (root, foo) = (server.root().await, server.foo().await);
    ok(server.put(&root, "key1").await);
    ok(server.put(&root, "other").await);
    ok(server
        .grant(&root, "role-test", "READ", "key", "key4")
        .await);
    for (key, end, want) in [
        ("key", "", None),
        ("key", "key3", None),
        ("key5", "", Some(DENIED)),
        ("key", "key6", Some(DENIED)),
        ("key", "\0", Some(DENIED)),
    ] {
        let mut watch = keys(key, end);
        watch["start_revision"] = json!(1);
        refused(
            server.post(NOBODY, "watch", watch.clone()).await,
            USER_EMPTY,
        );
        let answer = server.post(&foo, "watch", watch).await;
        match want {
            None => drop(ok(answer)),
            Some(want) => refused(answer, want),
        }
    }

    // The stream asks again: the number of a watch is not a permission.
    let id = ok(server.post(&root, "watch", keys("other", "")).await)["watch_id"].clone();
    let query = format!("?watch_id={id}");
    refused(
        server.stream(NOBODY, &query).await.err().unwrap(),
        USER_EMPTY,
    );
    refused(server.stream(&foo, &query).await.err().unwrap(), DENIED);
    assert!(server.stream(&root, &query).await.is_ok());
    // Without a number it is every key there is.
    refused(server.stream(NOBODY, "").await.err().unwrap(), USER_EMPTY);
    refused(server.stream(&foo, "").await.err().unwrap(), DENIED);
    assert!(server.stream(&root, "").await.is_ok());
}

/// The number of no watch is not the watch for everything.
#[tokio::test]
async fn a_watch_that_is_not_there_has_no_stream() {
    let server = Server::new();
    let (status, _) = server.stream(NOBODY, "?watch_id=99").await.err().unwrap();
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_watch_ends_when_its_user_loses_the_role() {
    let server = Server::guarded().await;
    let (root, foo) = (server.root().await, server.foo().await);
    ok(server.grant(&root, "role-test", "READ", "k", "l").await);
    let mut watch = server.watch(&foo, "k", "l").await;
    let mut of_root = server.watch(&root, "k", "l").await;
    ok(server.put(&root, "k1").await);
    assert!(next(&mut watch).await.unwrap().contains(&bytes("k1")));

    // A change that leaves the permission leaves the watch.
    ok(server
        .admin(&root, "role/add", json!({"name": "other"}))
        .await);
    ok(server.put(&root, "k2").await);
    assert!(next(&mut watch).await.unwrap().contains(&bytes("k2")));

    let revoke = json!({"name": "foo", "role": "role-test"});
    ok(server.admin(&root, "user/revoke", revoke).await);
    ok(server.put(&root, "k3").await);
    is_canceled(next(&mut watch).await, DENIED.2);
    assert_eq!(next(&mut watch).await, None);
    for key in ["k1", "k2", "k3"] {
        assert!(next(&mut of_root).await.unwrap().contains(&bytes(key)));
    }
}

/// It ends then, not with the next event, and with everything that ends a
/// permission or a token.
#[tokio::test]
async fn a_watch_ends_with_what_it_rests_on() {
    for (path, body, reason) in [
        (
            "role/revoke",
            json!({"role": "role-test", "key": b("k")}),
            DENIED,
        ),
        ("role/delete", json!({"role": "role-test"}), DENIED),
        ("user/delete", json!({"name": "foo"}), BAD_TOKEN),
        (
            "user/changepw",
            json!({"name": "foo", "password": "new"}),
            BAD_TOKEN,
        ),
    ] {
        let server = Server::guarded().await;
        let (root, foo) = (server.root().await, server.foo().await);
        ok(server.grant(&root, "role-test", "READ", "k", "").await);
        let mut watch = server.watch(&foo, "k", "").await;
        ok(server.admin(&root, path, body).await);
        is_canceled(next(&mut watch).await, reason.2);
        assert_eq!(next(&mut watch).await, None, "{path}");
    }
}

#[tokio::test]
async fn a_watch_of_nobody_ends_when_the_server_asks_who_it_is() {
    let server = Server::new();
    server.add_user(NOBODY, "root", "root", "root").await;
    let mut watch = server.watch(NOBODY, "k", "").await;
    ok(server.admin(NOBODY, "enable", json!({})).await);
    is_canceled(next(&mut watch).await, USER_EMPTY.2);
    assert_eq!(next(&mut watch).await, None);
}

/// History first, then what is new, each event once and none left out.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_watch_has_every_event_once() {
    let server = Server::new();
    let writer = server.clone();
    let writes = tokio::spawn(async move {
        for i in 0..400 {
            ok(writer.put(NOBODY, &format!("k{i:03}")).await);
        }
    });
    while server.0.current_revision() < 50 {
        tokio::task::yield_now().await;
    }
    let watch = json!({"key": b("k"), "range_end": b("l"), "start_revision": 1});
    let id = ok(server.post(NOBODY, "watch", watch).await)["watch_id"].clone();
    let mut events = server
        .stream(NOBODY, &format!("?watch_id={id}"))
        .await
        .ok()
        .unwrap();
    writes.await.unwrap();
    let mut seen = Vec::new();
    while seen.len() < 400 {
        let chunk = next(&mut events).await.unwrap();
        for line in chunk.lines().filter_map(|l| l.strip_prefix("data: ")) {
            let event: Value = serde_json::from_str(line).unwrap();
            seen.push(event["kv"]["mod_revision"].as_u64().unwrap());
        }
    }
    let once: BTreeSet<u64> = seen.iter().copied().collect();
    assert_eq!(seen, once.into_iter().collect::<Vec<_>>());
}

// ── Many at the same time ─────────────────────────────────────────────────

/// `TestHammerSimpleAuthenticate`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn many_sign_in_at_the_same_time() {
    let server = Server::guarded().await;
    let root = server.root().await;
    for i in 0..10 {
        let (name, key) = (format!("u{i}"), format!("k{i}"));
        server.add_user(&root, &name, "p", &name).await;
        ok(server.grant(&root, &name, "READWRITE", &key, "").await);
    }
    let tasks: Vec<_> = (0..100)
        .map(|n| {
            let server = server.clone();
            tokio::spawn(async move {
                let i = n % 10;
                let token = server.token(&format!("u{i}"), "p").await;
                ok(server.put(&token, &format!("k{i}")).await);
                let other = format!("k{}", (i + 1) % 10);
                refused(server.put(&token, &other).await, DENIED);
                refused(server.sign_in(&format!("u{i}"), "x").await, NOT_SIGNED_IN);
                token
            })
        })
        .collect();
    let mut tokens = HashSet::new();
    for task in tasks {
        assert!(tokens.insert(task.await.unwrap()));
    }
}

/// `TestAuthUserDeleteDuringOps`, `TestV3AuthOldRevConcurrent`: once the change
/// is answered, nothing passes that it forbids; no other request fails for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nothing_passes_after_a_permission_is_gone() {
    let server = Server::guarded().await;
    let (root, foo) = (server.root().await, server.foo().await);
    for _ in 0..20 {
        ok(server.grant(&root, "role-test", "READWRITE", "k", "").await);
        let writer = {
            let (server, foo) = (server.clone(), foo.clone());
            tokio::spawn(async move {
                let mut writes = 0;
                while server.put(&foo, "k").await.0 == StatusCode::OK {
                    writes += 1;
                    tokio::task::yield_now().await;
                }
                writes
            })
        };
        ok(server.put(&root, "other").await);
        ok(server.revoke(&root, "role-test", "k", "").await);
        let after = server.0.current_revision();
        writer.await.unwrap();
        assert_eq!(server.0.current_revision(), after);
    }
}

/// With a bridge the decision comes before the proposal.
#[tokio::test]
async fn nothing_is_proposed_that_is_not_permitted() {
    use crate::raft_bridge::test_doubles::RecordingBridge;
    let server = Server::guarded().await;
    let (root, foo) = (server.root().await, server.foo().await);
    ok(server.grant(&root, "role-test", "WRITE", "k", "").await);
    let bridge = Arc::new(RecordingBridge::leader());
    let call = |token: &str, path: &str, key: &str| {
        let request = Request::post(format!("/api/etcd/v3/kv/{path}"))
            .header("content-type", "application/json")
            .header("Authorization", token)
            .body(Body::from(
                json!({"key": b(key), "range_end": b("z")}).to_string(),
            ))
            .unwrap();
        let app = crate::routes::create_router_with_bridge(server.0.clone(), Some(bridge.clone()));
        async { app.oneshot(request).await.unwrap().status().as_u16() }
    };
    let proposed = || {
        bridge
            .propose_count
            .load(std::sync::atomic::Ordering::Relaxed)
    };
    assert_eq!(call(&foo, "put", "other").await, 403);
    assert_eq!(call(&foo, "deleterange", "k").await, 403);
    assert_eq!(call("x", "put", "k").await, 401);
    assert_eq!(proposed(), 0);
    assert_eq!(call(&foo, "put", "k").await, 200);
    assert_eq!(call(&root, "deleterange", "k").await, 200);
    assert_eq!(proposed(), 2);
}

// ── A simple model ────────────────────────────────────────────────────────

const ENDS: [&str; 7] = ["\0", "a", "aa", "b", "ba", "c", "d"];

#[derive(Debug, Clone)]
struct Span {
    key: usize,
    /// `None`: the key alone. `Some(0)`: no end.
    end: Option<usize>,
}

impl Span {
    fn key(&self) -> &'static str {
        ENDS[self.key]
    }
    fn end(&self) -> &'static str {
        self.end.map_or("", |end| ENDS[end])
    }
    fn has(&self, key: &str) -> bool {
        match self.end {
            None => key == self.key(),
            Some(0) => key >= self.key(),
            Some(end) => key >= self.key() && key < ENDS[end],
        }
    }
}

/// The first key of every stretch that the ends cut the keys into: nothing
/// starts or stops being permitted anywhere else.
fn every_key_that_matters() -> impl Iterator<Item = String> {
    ENDS.iter()
        .flat_map(|key| [key.to_string(), format!("{key}\0")])
}

#[derive(Debug, Clone)]
struct Op {
    kind: u8,
    span: Span,
    nested: bool,
}

fn span() -> impl Strategy<Value = Span> {
    let end = prop_oneof![Just(None), Just(Some(0)), (1..ENDS.len()).prop_map(Some)];
    (0..ENDS.len(), end).prop_filter_map("a range with keys in it", |(key, end)| {
        let empty = end.is_some_and(|end| end != 0 && end <= key);
        (!empty).then_some(Span { key, end })
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(200))]

    /// A request is permitted where each key it can touch is: that is looked up
    /// key by key here, and by merged intervals in the server.
    #[test]
    fn permissions_are_those_of_a_simple_model(
        grants in prop::collection::vec((0..2usize, 0..3u8, span()), 0..7),
        ops in prop::collection::vec(
            (0..4u8, span(), any::<bool>()).prop_map(|(kind, span, nested)| Op { kind, span, nested }),
            1..4,
        ),
    ) {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(async {
            let server = Server::guarded().await;
            let (root, foo) = (server.root().await, server.foo().await);
            ok(server.admin(&root, "role/add", json!({"name": "second"})).await);
            ok(server.admin(&root, "user/grant", json!({"user": "foo", "role": "second"})).await);

            // The last grant of the same range in the same role counts.
            let mut held: Vec<(usize, u8, Span)> = Vec::new();
            for (role, kind, span) in &grants {
                let name = ["role-test", "second"][*role];
                let kind_name = ["READ", "WRITE", "READWRITE"][*kind as usize];
                ok(server.grant(&root, name, kind_name, span.key(), span.end()).await);
                held.retain(|(r, _, s)| (r, s.key, s.end) != (role, span.key, span.end));
                held.push((*role, *kind, span.clone()));
            }
            let may = |write: bool, span: &Span| {
                every_key_that_matters().filter(|key| span.has(key)).all(|key| {
                    held.iter().any(|(_, kind, held)| {
                        (*kind == 2 || (*kind == 1) == write) && held.has(&key)
                    })
                })
            };

            let mut all = true;
            let mut parts = Vec::new();
            for op in &ops {
                let point = Span { key: op.span.key, end: None };
                let (path, name, body, want) = match op.kind {
                    0 => ("kv/range", "Range", keys(op.span.key(), op.span.end()), may(false, &op.span)),
                    1 => ("kv/put", "Put", json!({"key": b(op.span.key())}), may(true, &point)),
                    2 => ("kv/deleterange", "DeleteRange", keys(op.span.key(), op.span.end()), may(true, &op.span)),
                    _ => {
                        let mut body = keys(op.span.key(), op.span.end());
                        body["prev_kv"] = json!(true);
                        ("kv/deleterange", "DeleteRange", body, may(true, &op.span) && may(false, &op.span))
                    }
                };
                let answer = server.post(&foo, path, body.clone()).await;
                assert_eq!(answer.0 == StatusCode::OK, want, "{op:?} {held:?}");
                if op.kind == 0 {
                    let watch = server.post(&foo, "watch", body.clone()).await;
                    assert_eq!(watch.0, answer.0);
                }
                all &= want;
                let part = json!({ name: body });
                parts.push(if op.nested { json!({"Txn": {"failure": [part]}}) } else { part });
            }
            let before = server.0.current_revision();
            let answer = server.post(&foo, "kv/txn", json!({"success": parts})).await;
            // `checkIntervals` in key.go comes first. A transaction within does
            // not know what those behind it delete, and a delete of all keys from
            // one on (`\0`) does not count (`NewStringAffineInterval`).
            let changes_twice = ops.iter().enumerate().any(|(i, put)| {
                put.kind == 1 && ops.iter().enumerate().any(|(j, other)| match other.kind {
                    0 => false,
                    1 => j != i && other.span.key == put.span.key,
                    _ => other.span.end != Some(0)
                        && other.span.has(put.span.key())
                        && !(put.nested && other.nested && j > i),
                })
            });
            if changes_twice {
                refused(answer, (400, 3, "etcdserver: duplicate key given in txn request"));
                assert_eq!(server.0.current_revision(), before);
                return;
            }
            assert_eq!(answer.0 == StatusCode::OK, all, "{ops:?} {held:?}");
            if !all {
                refused(answer, DENIED);
                assert_eq!(server.0.current_revision(), before);
            }
        });
    }
}

// ── A data folder ─────────────────────────────────────────────────────────

fn restored(server: &Server) -> Server {
    let bytes = crate::snap_db::save_from_store(&server.0, 1);
    let (store, _) = crate::snap_db::restore_into_store(&bytes).unwrap();
    Server(Arc::new(store))
}

/// `TestRecoverFromSnapshot`, `TestRecover`: after a restart the server asks
/// for the same users, and the tokens are gone.
#[tokio::test]
async fn users_and_permissions_are_there_after_a_restart() {
    let server = Server::guarded().await;
    let (root, foo) = (server.root().await, server.foo().await);
    ok(server.grant(&root, "role-test", "READ", "k", "l").await);
    ok(server.put(&root, "k1").await);
    let server = restored(&restored(&server));
    refused(server.get(NOBODY, "k1", "").await, USER_EMPTY);
    refused(server.get(&foo, "k1", "").await, BAD_TOKEN);
    refused(server.sign_in("foo", "wrong").await, NOT_SIGNED_IN);
    let foo = server.foo().await;
    assert_eq!(ok(server.get(&foo, "k", "l").await)["count"], 1);
    refused(server.put(&foo, "k1").await, DENIED);
    ok(server.put(&server.root().await, "k1").await);
}

/// A folder without users is written as it always was, so that a server of
/// before can read it; users come with the second version of the format.
#[tokio::test]
async fn a_folder_without_users_keeps_its_format() {
    let version = |store: &KvStore| {
        let bytes = crate::snap_db::save_from_store(store, 1);
        crate::snap_db::parse_snap(&bytes).unwrap().header.version
    };
    let server = Server::new();
    ok(server.put(NOBODY, "k").await);
    assert_eq!(version(&server.0), 1);
    let server = restored(&server);
    ok(server.get(NOBODY, "k", "").await);

    // Users that are not asked for yet are kept too.
    server.add_user(NOBODY, "root", "root", "root").await;
    assert_eq!(version(&server.0), 2);
    let server = restored(&server);
    ok(server.put(NOBODY, "k").await);
    ok(server.admin(NOBODY, "enable", json!({})).await);
    ok(server.put(&server.root().await, "k").await);
}

// ── Tokens ────────────────────────────────────────────────────────────────

/// `simpleTokenTTLKeeper` in simple_token.go: use renews a token, time ends it.
#[tokio::test]
async fn a_token_lives_as_long_as_it_is_used() {
    let server = Server::guarded().await;
    server.0.set_auth_token_ttl(Duration::from_millis(600));
    let (used, unused) = (server.root().await, server.root().await);
    for _ in 0..6 {
        tokio::time::sleep(Duration::from_millis(200)).await;
        ok(server.put(&used, "k").await);
    }
    refused(server.put(&unused, "k").await, BAD_TOKEN);
    tokio::time::sleep(Duration::from_millis(700)).await;
    refused(server.put(&used, "k").await, BAD_TOKEN);
}

// ── Every route ───────────────────────────────────────────────────────────

/// A request that needs a permission which only root has, for each route that
/// decides by the request.
fn request_for_root(path: &str) -> Value {
    let secret = keys("secret", "");
    match path {
        "v3/kv/range" | "v3/kv/deleterange" | "v3/kv/put" | "v3/watch" => secret,
        "v3/kv/txn" => json!({"compare": [secret]}),
        "v3/watch/stream" | "v3/lease/leases" => json!({}),
        "v3/lease/revoke" | "v3/lease/keepalive" | "v3/lease/timetolive" => {
            json!({"ID": 7, "keys": true})
        }
        "v3/auth/user/get" => json!({"name": "root"}),
        "v3/auth/role/get" => json!({"role": "root"}),
        "v3/maintenance/alarm" => json!({"action": "Activate"}),
        _ => panic!("{path} decides by the request: which one is for root only?"),
    }
}

/// Each route has a rule, and the server keeps to it.
#[tokio::test]
async fn every_route_has_a_decision_and_keeps_to_it() {
    let source = include_str!("routes.rs");
    let (source, _) = source.split_once("#[cfg(test)]").unwrap();
    assert_eq!(
        source.matches(".route(").count(),
        1,
        "routes come from the table"
    );
    let table = include_str!("../AUTH.md");
    let decisions = decisions();
    assert!(decisions.len() > 40);

    for (method, path, rule) in decisions {
        let row = format!("| `{method} {path}` | {rule} |");
        assert!(table.contains(&row), "AUTH.md has no row {row}");
        let path = path.strip_prefix("/api/etcd/").unwrap();

        let server = Server::guarded().await;
        let (root, foo) = (server.root().await, server.foo().await);
        let lease = json!({"TTL": 90, "ID": 7});
        ok(server.post(&root, "lease/grant", lease).await);
        ok(server.put_with_lease(&root, "secret", 7).await);

        let body = match rule {
            Rule::Request => request_for_root(path),
            _ => json!({}),
        };
        let call = |token: &str| {
            let request = Request::builder()
                .method(&method)
                .uri(format!("/api/etcd/{path}"))
                .header("content-type", "application/json");
            let request = match token {
                NOBODY => request,
                token => request.header("Authorization", token),
            };
            let request = request.body(Body::from(body.to_string())).unwrap();
            let app = create_router(server.0.clone());
            async move {
                let response = app.oneshot(request).await.unwrap();
                let status = response.status();
                // What is no refusal may be a stream without an end.
                if status == StatusCode::OK {
                    return (status, Value::Null);
                }
                let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
                (status, serde_json::from_slice(&bytes).unwrap_or_default())
            }
        };
        let passes = |(_, body): Answer| {
            let message = body["message"].as_str().unwrap_or_default();
            for refusal in [USER_EMPTY, BAD_TOKEN, DENIED] {
                assert_ne!(message, refusal.2, "{path}");
            }
        };
        println!("{path}");
        if rule == Rule::Open {
            passes(call(NOBODY).await);
            passes(call("x").await);
            continue;
        }
        refused(call(NOBODY).await, USER_EMPTY);
        refused(call("x").await, BAD_TOKEN);
        match rule {
            Rule::SignedIn => passes(call(&foo).await),
            _ => refused(call(&foo).await, DENIED),
        }
        passes(call(&root).await);
    }
}

// ── Users without a password ──────────────────────────────────────────────

/// `TestUserNoPasswordAdd` and `CheckPassword` in store.go: such a user is
/// there, can have roles, and nobody signs in with a password as that user.
#[tokio::test]
async fn nobody_signs_in_as_a_user_without_a_password() {
    let server = Server::guarded().await;
    let root = server.root().await;
    for (name, more) in [("x", json!({"password": ""})), ("y", json!({}))] {
        let mut user = more;
        user["name"] = json!(name);
        user["options"] = json!({"no_password": true});
        ok(server.admin(&root, "user/add", user).await);
        // As in etcd, a password that is given later does not count either.
        for password in ["", "p"] {
            refused(server.sign_in(name, password).await, NOT_SIGNED_IN);
            let change = json!({"name": name, "password": password});
            ok(server.admin(&root, "user/changepw", change).await);
            refused(server.sign_in(name, password).await, NOT_SIGNED_IN);
        }
    }
    let server = restored(&server);
    refused(server.sign_in("x", "").await, NOT_SIGNED_IN);
    refused(server.sign_in("x", "p").await, NOT_SIGNED_IN);
    // What the option says is the default, too.
    let root = server.root().await;
    let user = json!({"name": "z", "password": "p", "options": {"noPassword": false}});
    ok(server.admin(&root, "user/add", user).await);
    server.token("z", "p").await;
}

/// A hash instead of a password is not taken, and not dropped in silence: the
/// user would have the empty password.
#[tokio::test]
async fn a_hashed_password_is_refused() {
    let server = Server::guarded().await;
    let root = server.root().await;
    for (path, name) in [("user/add", "x"), ("user/changepw", "foo")] {
        let body = json!({"name": name, "password": "", "hashedPassword": "aGFzaA=="});
        let (status, _) = server.admin(&root, path, body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}");
    }
    server.foo().await;
}

// ── Bytes as base-64 text ─────────────────────────────────────────────────

/// Bytes are base-64 text in etcd's JSON. A permission in plain text would be
/// for other keys than it says.
#[tokio::test]
async fn a_permission_is_written_in_base64() {
    let server = Server::guarded().await;
    let root = server.root().await;
    for (key, end) in [
        ("Keys", "Keyt!"),
        ("key!", "a2V6"),
        ("/data/", "/data0"),
        ("key!", ""),
    ] {
        let mut perm = json!({"permType": "READ", "key": key});
        if !end.is_empty() {
            perm["range_end"] = json!(end);
        }
        let grant = json!({"name": "role-test", "perm": perm});
        let (status, body) = server.admin(&root, "role/grant", grant).await;
        assert_eq!((status.as_u16(), &body["code"]), (400, &json!(3)), "{key}");
        let mut revoke = perm;
        revoke["role"] = json!("role-test");
        let (status, body) = server.admin(&root, "role/revoke", revoke).await;
        assert_eq!((status.as_u16(), &body["code"]), (400, &json!(3)), "{key}");
    }
    let role = json!({"role": "role-test"});
    let role = ok(server.admin(&root, "role/get", role).await);
    assert_eq!(role["perm"], json!([]));
}

/// One request is read in one way: plain text throughout, or base-64.
#[tokio::test]
async fn a_request_is_not_read_half_as_base64_and_half_as_text() {
    let server = Server::new();
    let mixed = json!({"key": "Keys", "range_end": "Keyt!"});
    let put = json!({"key": "Keys", "value": "plain text"});
    for (path, body) in [
        ("kv/range", mixed.clone()),
        ("kv/deleterange", mixed.clone()),
        ("watch", mixed.clone()),
        ("kv/put", put.clone()),
        (
            "kv/txn",
            json!({"compare": [{"key": "Keys", "value": "a text"}]}),
        ),
        ("kv/txn", json!({"success": [{"Range": mixed}]})),
        (
            "kv/txn",
            json!({"compare": [{"key": "a key"}], "failure": [{"Txn": {"success": [{"Put": {"key": "Keys"}}]}}]}),
        ),
    ] {
        let (status, body) = server.post(NOBODY, path, body).await;
        assert_eq!((status.as_u16(), &body["code"]), (400, &json!(3)), "{path}");
    }
    assert_eq!(server.0.current_revision(), 1);
    // An empty text is the same in both.
    ok(server.post(NOBODY, "kv/put", json!({"key": "a key"})).await);
    ok(server
        .post(NOBODY, "kv/put", json!({"key": "a key", "value": "a text"}))
        .await);
    assert!(server.holds("a key"));
}

/// `key` and `range_end` as bytes.
fn raw(key: &[u8], end: Option<&[u8]>) -> Value {
    let mut keys = json!({ "key": b64::encode(key) });
    if let Some(end) = end {
        keys["range_end"] = json!(b64::encode(end));
    }
    keys
}

/// Keys are bytes, and so are the limits of a range.
#[tokio::test]
async fn the_start_of_a_range_may_be_no_text() {
    let server = Server::guarded().await;
    let (root, foo) = (server.root().await, server.foo().await);
    let all = ["п", "р", "\u{ff5e}", "\u{1f600}"];
    for key in all {
        ok(server.put(&root, key).await);
    }
    let count = |keys: Value| {
        let (server, root) = (server.clone(), root.clone());
        async move { ok(server.post(&root, "kv/range", keys).await)["count"].clone() }
    };
    assert_eq!(count(raw(&[0xfe], Some(b"\0"))).await, 0);
    assert_eq!(count(raw(&[0xfe], Some(&[0xff]))).await, 0);
    assert_eq!(count(raw(&[0xf0], Some(b"\0"))).await, 1);
    assert_eq!(count(raw(&[0xd0], Some(&[0xd1]))).await, 1);
    let delete = raw(&[0xfe], Some(b"\0"));
    let done = ok(server.post(&root, "kv/deleterange", delete).await);
    assert_eq!(done["deleted"], 0);

    let grant = |keys: Value| {
        let mut perm = keys;
        perm["permType"] = json!("READ");
        json!({"name": "role-test", "perm": perm})
    };
    for (key, end) in [(&[0xfe][..], Some(&[0xff][..])), (&[0xfe], None)] {
        let mut keys = raw(key, end);
        ok(server.admin(&root, "role/grant", grant(keys.clone())).await);
        ok(server.post(&foo, "kv/range", keys.clone()).await);
        refused(server.get(&foo, "\u{ff5e}", "").await, DENIED);
        keys["role"] = json!("role-test");
        ok(server.admin(&root, "role/revoke", keys).await);
    }
    ok(server
        .admin(&root, "role/grant", grant(raw(&[0xd0], Some(&[0xd1]))))
        .await);
    ok(server.get(&foo, "п", "").await);
    for key in &all[1..] {
        refused(server.get(&foo, key, "").await, DENIED);
    }
    let mut revoke = raw(&[0xd0], Some(&[0xd1]));
    revoke["role"] = json!("role-test");
    ok(server.admin(&root, "role/revoke", revoke).await);
    refused(server.get(&foo, "п", "").await, DENIED);
}

// ── A request whose body comes later ──────────────────────────────────────

/// The body of a request that says when the server asks for it.
struct Later {
    asked: Option<oneshot::Sender<()>>,
    chunks: mpsc::Receiver<String>,
}

impl tokio_stream::Stream for Later {
    type Item = Result<String, std::convert::Infallible>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context) -> Poll<Option<Self::Item>> {
        if let Some(asked) = self.asked.take() {
            let _ = asked.send(());
        }
        self.chunks.poll_recv(cx).map(|chunk| chunk.map(Ok))
    }
}

/// A request that has been let in, and its body only after `meanwhile`.
async fn in_two_parts(
    server: &Server,
    token: &str,
    path: &str,
    body: Value,
    meanwhile: impl std::future::Future<Output = ()>,
) -> Answer {
    let (asked, wait) = oneshot::channel();
    let (send, chunks) = mpsc::channel(1);
    let asked = Some(asked);
    let mut request =
        Request::post(format!("/api/etcd/v3/{path}")).header("content-type", "application/json");
    if token != NOBODY {
        request = request.header("Authorization", token);
    }
    let request = request.body(Body::from_stream(Later { asked, chunks }));
    let change = async {
        wait.await.unwrap();
        meanwhile.await;
        send.send(body.to_string()).await.unwrap();
        drop(send);
    };
    tokio::join!(server.request(request.unwrap()), change).0
}

/// Members are changed by whoever is root when it is done, not when the request
/// began.
#[tokio::test]
async fn a_change_of_members_is_decided_when_it_is_done() {
    let learner = json!({"peerURLs": ["http://192.0.2.1:2380"], "isLearner": true});
    let requests = |id: &Value| {
        [
            ("cluster/member/add", learner.clone()),
            ("cluster/member/remove", json!({"ID": id})),
            (
                "cluster/member/update",
                json!({"ID": id, "peerURLs": ["http://192.0.2.9:2380"]}),
            ),
            ("cluster/member/promote", json!({"ID": id})),
            (
                "cluster/joint/enter",
                json!({"adds": [learner], "removes": []}),
            ),
        ]
    };
    for i in 0..5 {
        // The user is deleted.
        let server = Server::guarded().await;
        let root = server.root().await;
        server.add_user(&root, "admin", "p", "of-admin").await;
        let grant = json!({"user": "admin", "role": "root"});
        ok(server.admin(&root, "user/grant", grant).await);
        let admin = server.token("admin", "p").await;
        let added = ok(server
            .post(&root, "cluster/member/add", learner.clone())
            .await);
        let (path, body) = requests(&added["member"]["id"])[i].clone();
        let members = || serde_json::to_value(server.0.member_list().members).unwrap();
        let before = members();
        let delete = async {
            ok(server
                .admin(&root, "user/delete", json!({"name": "admin"}))
                .await);
        };
        let answer = in_two_parts(&server, &admin, path, body.clone(), delete).await;
        refused(answer, BAD_TOKEN);
        assert_eq!(members(), before, "{path}");
        assert!(server.0.current_joint().is_none(), "{path}");

        // Authentication is enabled.
        ok(server.admin(&root, "disable", json!({})).await);
        let enable = async {
            ok(server.admin(NOBODY, "enable", json!({})).await);
        };
        let answer = in_two_parts(&server, NOBODY, path, body.clone(), enable).await;
        refused(answer, USER_EMPTY);
        assert_eq!(members(), before, "{path}");

        // Nothing happens meanwhile.
        let root = server.root().await;
        ok(in_two_parts(&server, &root, path, body, async {}).await);
    }
}

// ── What a watch is told ──────────────────────────────────────────────────

/// The events of a stream until there are `n`, as type and key.
async fn events(stream: &mut Events, n: usize) -> Vec<(String, String)> {
    let mut seen = Vec::new();
    while seen.len() < n {
        let chunk = next(stream).await.expect("an event");
        for line in chunk.lines().filter_map(|l| l.strip_prefix("data: ")) {
            let event: Value = serde_json::from_str(line).unwrap();
            let key: Vec<u8> = serde_json::from_value(event["kv"]["key"].clone()).unwrap();
            let kind = event["event_type"].as_str().unwrap().to_string();
            seen.push((kind, String::from_utf8(key).unwrap()));
        }
    }
    seen
}

/// Keys that one request deletes have one revision and an event each.
#[tokio::test]
async fn a_watch_has_every_key_of_a_delete() {
    let server = Server::new();
    for key in ["k2", "k1", "k3"] {
        ok(server.put(NOBODY, key).await);
    }
    let revision = server.0.current_revision();
    let deleted = ok(server.delete(NOBODY, "k", "l").await);
    assert_eq!(deleted["deleted"], 3);
    let mut watch = keys("k", "l");
    watch["start_revision"] = json!(revision + 1);
    let made = ok(server.post(NOBODY, "watch", watch).await);
    assert_eq!(made["events"].as_array().unwrap().len(), 3);
    let query = format!("?watch_id={}", made["watch_id"]);
    let mut stream = server.stream(NOBODY, &query).await.ok().unwrap();
    let delete = |key: &str| ("Delete".to_string(), key.to_string());
    let all = ["k1", "k2", "k3"].map(delete);
    assert_eq!(events(&mut stream, 3).await, all);
    // Each of them is gone then, and was there before.
    for key in ["k1", "k2", "k3"] {
        for (at, count) in [(revision, 1), (revision + 1, 0)] {
            let mut range = keys(key, "");
            range["revision"] = json!(at);
            assert_eq!(
                ok(server.post(NOBODY, "kv/range", range).await)["count"],
                count
            );
        }
    }
}

/// `ErrCompacted`: a watch that starts before what there still is says so.
#[tokio::test]
async fn a_watch_of_what_is_compacted_ends_with_the_error() {
    const COMPACTED: &str = "etcdserver: mvcc: required revision has been compacted";
    let server = Server::new();
    let early = ok(server.post(NOBODY, "watch", keys("k", "l")).await);
    for key in ["k1", "k2", "k3"] {
        ok(server.put(NOBODY, key).await);
    }
    let revision = server.0.current_revision();
    let compact = json!({ "revision": revision });
    ok(server.post(NOBODY, "kv/compaction", compact).await);

    let watch_from = |start: u64| {
        let mut watch = keys("k", "l");
        watch["start_revision"] = json!(start);
        watch
    };
    let late = ok(server.post(NOBODY, "watch", watch_from(revision - 1)).await);
    assert_eq!(
        (&late["canceled"], &late["compact_revision"]),
        (&json!(true), &json!(revision))
    );
    for id in [&early["watch_id"], &late["watch_id"]] {
        let query = format!("?watch_id={id}");
        let mut stream = server.stream(NOBODY, &query).await.ok().unwrap();
        let last = next(&mut stream).await;
        assert!(last
            .as_ref()
            .is_some_and(|event| { event.contains(&format!("\"compact_revision\":{revision}")) }));
        is_canceled(last, COMPACTED);
        assert_eq!(next(&mut stream).await, None);
    }

    // The revision itself is still there, as in etcd.
    let made = ok(server.post(NOBODY, "watch", watch_from(revision)).await);
    assert_eq!(made["events"].as_array().unwrap().len(), 1);
    let mut old = keys("k", "l");
    old["revision"] = json!(revision - 1);
    refused(
        server.post(NOBODY, "kv/range", old).await,
        (400, 11, COMPACTED),
    );
    // What has not been written yet cannot be compacted, and the watches after
    // it would have nothing to start with.
    let future = json!({"revision": revision + 10});
    refused(
        server.post(NOBODY, "kv/compaction", future).await,
        (
            400,
            11,
            "etcdserver: mvcc: required revision is a future revision",
        ),
    );
}

// ── With a bridge ─────────────────────────────────────────────────────────

impl Server {
    /// Sends a request to a server that proposes its writes to `bridge`.
    async fn bridged(
        &self,
        bridge: &Arc<RecordingBridge>,
        token: &str,
        path: &str,
        body: Value,
    ) -> Answer {
        let app = create_router_with_bridge(self.0.clone(), Some(bridge.clone()));
        let mut request = Request::post(format!("/api/etcd/v3/{path}"))
            .header("content-type", "application/json");
        if token != NOBODY {
            request = request.header("Authorization", token);
        }
        let request = request.body(Body::from(body.to_string())).unwrap();
        let response = app.oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or_default())
    }
}

/// `ErrLeaseNotFound` in txn.go, before anything is proposed.
#[tokio::test]
async fn a_put_to_a_lease_that_is_not_there_is_not_proposed() {
    let server = Server::new();
    let bridge = Arc::new(RecordingBridge::leader());
    let proposed = || bridge.propose_count.load(Ordering::Relaxed);
    let put = |lease: i64| json!({"key": b("k"), "value": b("v"), "lease": lease});
    refused(
        server.bridged(&bridge, NOBODY, "kv/put", put(99)).await,
        NO_LEASE,
    );
    assert_eq!(proposed(), 0);
    let lease = server.lease(NOBODY).await;
    ok(server.bridged(&bridge, NOBODY, "kv/put", put(lease)).await);
    assert_eq!(proposed(), 1);
}

/// Users and roles are those of one node, so a cluster does not ask for them.
#[tokio::test]
async fn authentication_is_not_enabled_with_a_bridge() {
    let server = Server::new();
    server.add_user(NOBODY, "root", "root", "root").await;
    let bridge = Arc::new(RecordingBridge::leader());
    let enable = || server.bridged(&bridge, NOBODY, "auth/enable", json!({}));
    assert_eq!(enable().await.0, StatusCode::BAD_REQUEST);
    ok(server.put(NOBODY, "k").await);
    ok(server.admin(NOBODY, "enable", json!({})).await);
    refused(enable().await, USER_EMPTY);
}

// ── Sign-ins that wait ────────────────────────────────────────────────────

/// Not more than some wait, and fewer of one name: the others get in.
#[tokio::test]
async fn sign_ins_do_not_wait_without_end() {
    const TOO_MANY: Refusal = (429, 8, "etcdserver: too many requests");
    let server = Server::guarded().await;
    let hashing = server.0.auth.hashing.clone();
    let all = hashing.available_permits() as u32;
    let held = hashing.acquire_many(all).await.unwrap();
    let sign_in = |name: String, password: &'static str| {
        let server = server.clone();
        tokio::spawn(async move { server.sign_in(&name, password).await })
    };
    let wrong: Vec<_> = (0..60).map(|_| sign_in("root".into(), "wrong")).collect();
    let right = sign_in("foo".into(), "bar");
    let others: Vec<_> = (0..500).map(|i| sign_in(format!("n{i}"), "p")).collect();
    // Whoever is not let in is told so at once.
    let refusals = async {
        while wrong
            .iter()
            .chain(&others)
            .filter(|t| t.is_finished())
            .count()
            < 60 + 500 - 128
        {
            tokio::task::yield_now().await;
        }
    };
    tokio::time::timeout(Duration::from_secs(5), refusals)
        .await
        .expect("most are refused while nobody can sign in");
    assert!(!right.is_finished());
    drop(held);
    ok(right.await.unwrap());
    let mut waited = 0;
    for task in wrong {
        let answer = task.await.unwrap();
        if answer.0 == StatusCode::TOO_MANY_REQUESTS {
            refused(answer, TOO_MANY);
        } else {
            refused(answer, NOT_SIGNED_IN);
            waited += 1;
        }
    }
    assert!((1..=10).contains(&waited), "{waited} of one name waited");
    for task in others {
        task.await.unwrap();
    }
    // Places are free again.
    server.root().await;
}

// ── Comparisons and leases ────────────────────────────────────────────────

/// `applyCompare` in txn.go: a comparison may be for a range, and has to be so
/// for every key in it.
#[tokio::test]
async fn a_comparison_may_be_for_a_range() {
    let server = Server::guarded().await;
    let (root, foo) = (server.root().await, server.foo().await);
    for key in ["k1", "k2", "k2"] {
        ok(server.put(&root, key).await);
    }
    let compare = |end: &str, what: Value| {
        let mut compare = keys("k", end);
        for (name, value) in what.as_object().unwrap() {
            compare[name] = value.clone();
        }
        json!({ "compare": [compare] })
    };
    for (what, end, succeeds) in [
        (
            json!({"target": "Version", "result": "Greater", "version": 0}),
            "l",
            true,
        ),
        (
            json!({"target": "Version", "result": "Equal", "version": 1}),
            "l",
            false,
        ),
        (
            json!({"target": "Version", "result": "Equal", "version": 1}),
            "k2",
            true,
        ),
        (
            json!({"target": "Version", "result": "Less", "version": 2}),
            "\0",
            false,
        ),
        (
            json!({"target": "Value", "result": "Equal", "value": b("v")}),
            "l",
            true,
        ),
        (
            json!({"target": "Value", "result": "Greater", "value": b("u")}),
            "l",
            true,
        ),
        (
            json!({"target": "Value", "result": "Less", "value": b("u")}),
            "l",
            false,
        ),
        // Where there is no key, a comparison of the value fails in any case.
        (
            json!({"target": "Value", "result": "NotEqual", "value": b("u")}),
            "k0",
            false,
        ),
        (json!({"target": "Value", "result": "Equal"}), "k0", false),
        (
            json!({"target": "Version", "result": "Equal", "version": 0}),
            "k0",
            true,
        ),
    ] {
        let answer = ok(server
            .post(&root, "kv/txn", compare(end, what.clone()))
            .await);
        assert_eq!(answer["succeeded"], succeeds, "{what} up to {end:?}");
    }
    // It asks for the permission to read all of it.
    ok(server.grant(&root, "role-test", "READ", "k", "k2").await);
    let version = json!({"target": "Version"});
    ok(server
        .post(&foo, "kv/txn", compare("k2", version.clone()))
        .await);
    refused(
        server.post(&foo, "kv/txn", compare("l", version)).await,
        DENIED,
    );
}

/// `minLeaseTTL` in lessor.go: a shorter lease gets the shortest there is.
#[tokio::test]
async fn a_lease_has_a_shortest_time() {
    let server = Server::new();
    for (ttl, granted) in [(i64::MIN, 2), (-1, 2), (0, 2), (1, 2), (2, 2), (3, 3)] {
        let lease = ok(server
            .post(NOBODY, "lease/grant", json!({ "TTL": ttl }))
            .await);
        assert_eq!(lease["TTL"], granted, "{ttl}");
        let id = lease["ID"].as_i64().unwrap();
        let left = ok(server.on_lease(NOBODY, "timetolive", id).await);
        assert_eq!(left["grantedTTL"].as_i64(), Some(granted));
    }
}

/// Between `п` and the first text behind its prefix there can be other keys.
#[tokio::test]
async fn a_range_ends_where_the_client_says() {
    let server = Server::guarded().await;
    let (root, foo) = (server.root().await, server.foo().await);
    let end = [0xd0, 0xc0];
    let behind = [0xd0, 0xc1, b'x'];
    for key in ["п".as_bytes(), &behind] {
        let put = json!({"key": b64::encode(key), "value": b64::encode(&[0xff])});
        ok(server.post(&root, "kv/put", put).await);
    }
    let grant = json!({"name": "role-test", "perm": {
        "permType": "READWRITE", "key": b("п"), "range_end": b64::encode(&end)}});
    ok(server.admin(&root, "role/grant", grant).await);
    let key = |key: &[u8]| raw(key, None);
    ok(server.post(&foo, "kv/range", key("п".as_bytes())).await);
    refused(server.post(&foo, "kv/range", key(&behind)).await, DENIED);
    // Users and roles are the same after a restart.
    let saved = server.0.auth_snapshot().unwrap();
    let saved = serde_json::from_str(&serde_json::to_string(&saved).unwrap()).unwrap();
    server.0.restore_auth(saved).unwrap();
    let foo = server.foo().await;
    let range = raw("п".as_bytes(), Some(&end));
    let deleted = ok(server.post(&foo, "kv/deleterange", range).await);
    assert_eq!(deleted["deleted"], 1);
    let root = server.root().await;
    let left = ok(server.post(&root, "kv/range", key(&behind)).await);
    assert_eq!(left["count"], 1);
    let kv = &left["kvs"][0];
    let bytes = |value: &Value| -> Vec<u8> { serde_json::from_value(value.clone()).unwrap() };
    assert_eq!(bytes(&kv["value"]), b64::encode(&[0xff]).into_bytes());
}

/// `checkTxnRequest` and `checkIntervals` in etcd's key.go.
#[tokio::test]
async fn a_transaction_changes_a_key_once() {
    let server = Server::new();
    let put = |key: &str| json!({"Put": {"key": b(key), "value": b("x")}});
    let txn = |ops: Vec<Value>| json!({"compare": [], "success": ops, "failure": []});
    let twice = server
        .post(NOBODY, "kv/txn", txn(vec![put("k"), put("k")]))
        .await;
    let text = "etcdserver: duplicate key given in txn request";
    refused(twice, (400, 3, text));
    let many = (0..129).map(|n| put(&n.to_string())).collect();
    let many = server.post(NOBODY, "kv/txn", txn(many)).await;
    let text = "etcdserver: too many operations in txn request";
    refused(many, (400, 3, text));
    assert_eq!(server.0.current_revision(), 1);
    ok(server
        .post(NOBODY, "kv/txn", txn(vec![put("k"), put("l")]))
        .await);
}

/// One node that did it alone would have other keys than the rest.
#[tokio::test]
async fn what_raft_does_not_carry_is_refused() {
    let server = Server::new();
    let bridge = Arc::new(RecordingBridge::leader());
    let put = json!({"Put": {"key": b("k"), "value": b("x")}});
    let no_text = json!({"key": b64::encode(&[0xff]), "value": ""});
    let from = json!({"key": b64::encode(&[0xff]), "range_end": b64::encode(&[0])});
    for (path, body) in [
        ("kv/txn", json!({ "success": [put] })),
        ("lease/grant", json!({"TTL": 60})),
        ("lease/revoke", json!({"ID": 1})),
        ("kv/put", no_text),
        ("kv/deleterange", from),
    ] {
        let (status, _) = server.bridged(&bridge, NOBODY, path, body).await;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{path}");
    }
    assert_eq!(bridge.propose_count.load(Ordering::Relaxed), 0);
    assert_eq!(server.0.current_revision(), 1);
    assert!(server.0.lease_leases().leases.is_empty());
}

/// What is not on the disk can become another change, if the power goes.
#[tokio::test]
async fn an_event_is_sent_when_its_change_is_kept() {
    let server = Server::new();
    server.0.has_a_log();
    ok(server.put(NOBODY, "early").await);
    let mut watch = keys("\0", "\0");
    watch["start_revision"] = json!(1);
    let made = ok(server.post(NOBODY, "watch", watch).await);
    let query = format!("?watch_id={}", made["watch_id"]);
    let mut stream = server.stream(NOBODY, &query).await.ok().unwrap();
    ok(server.put(NOBODY, "late").await);
    for (key, revision) in [("early", 2), ("late", 3)] {
        let soon = tokio::time::timeout(Duration::from_millis(200), stream.next());
        assert!(soon.await.is_err(), "{key} is not kept yet");
        server.0.is_kept_up_to(revision);
        let event = next(&mut stream).await.unwrap();
        assert!(event.contains(&bytes(key)), "{event}");
    }
}
