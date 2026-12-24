// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What a provider says about a user is there afterwards (RFC 7644 sections
//! 3.3, 3.5.1 and 3.5.2), or the answer is an error.

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use cave_auth::okta::scim_router;
use cave_auth::tokens::TokenStore;
use serde_json::{Value, json};
use tower::ServiceExt;

const USERS: &str = "/scim/v2/Users";

fn app() -> Router {
    scim_router(Arc::new(TokenStore::new(b"")))
}

async fn send(app: &Router, method: &str, path: &str, body: &Value) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .expect("a request");
    let answer = app.clone().oneshot(request).await.expect("an answer");
    let status = answer.status();
    let body = axum::body::to_bytes(answer.into_body(), 10_000).await;
    let body = serde_json::from_slice(&body.expect("the body"));
    (status, body.unwrap_or(Value::Null))
}

/// Adds a user, and returns the path and what is there.
async fn add(app: &Router, user: Value) -> (String, Value) {
    let (status, user) = send(app, "POST", USERS, &user).await;
    assert_eq!(status, StatusCode::CREATED, "{user}");
    let path = format!("{USERS}/{}", user["id"].as_str().expect("an ID"));
    (path, user)
}

fn alice() -> Value {
    json!({
        "userName": "alice", "active": true,
        "name": {"givenName": "Alice", "familyName": "A"},
        "emails": [
            {"value": "work@example.com", "type": "work", "primary": true},
            {"value": "home@example.com", "type": "home"},
        ],
        "groups": [{"value": "g1", "display": "one"}],
    })
}

/// The values of a list.
fn values(list: &Value) -> Vec<&str> {
    let list = list.as_array().expect("a list");
    list.iter()
        .filter_map(|one| one["value"].as_str())
        .collect()
}

/// RFC 7643 section 2.1.
#[tokio::test]
async fn names_are_the_same_in_small_and_capital_letters() {
    let app = app();
    let user = json!({
        "USERNAME": "alice", "Active": "True",
        "Name": {"GivenName": "Alice"},
        "Emails": [{"Value": "a@example.com", "Type": "work", "Primary": "True"}],
        "displayName": "not kept",
    });
    let (path, added) = add(&app, user.clone()).await;
    let (status, put) = send(&app, "PUT", &path, &user).await;
    assert_eq!(status, StatusCode::OK);
    for user in [added, put] {
        assert_eq!(user["userName"], "alice");
        assert_eq!(user["active"], true);
        assert_eq!(user["name"]["givenName"], "Alice");
        assert_eq!(user["emails"][0]["value"], "a@example.com");
        assert_eq!(user["emails"][0]["type"], "work");
        assert_eq!(user["emails"][0]["primary"], true);
    }
}

/// They are read only: what is said about them is left out (RFC 7643 section
/// 4.1.2, RFC 7644 section 3.5.1).
#[tokio::test]
async fn the_groups_of_a_user_are_not_set_here() {
    let app = app();
    let (path, added) = add(&app, alice()).await;
    assert_eq!(added["groups"], json!([]));
    let (status, put) = send(&app, "PUT", &path, &alice()).await;
    assert_eq!((status, &put["groups"]), (StatusCode::OK, &json!([])));
}

/// `active` is not required (RFC 7643 section 8.7.1).
#[tokio::test]
async fn without_active_a_user_is_active_or_as_before() {
    let app = app();
    for user in [
        json!({"userName": "alice"}),
        json!({"userName": "alice", "active": null}),
    ] {
        let (path, added) = add(&app, user.clone()).await;
        assert_eq!(added["active"], true, "{user}");
        let ended = json!({"userName": "alice", "active": false});
        for (body, active) in [(&user, true), (&ended, false), (&user, false)] {
            let (status, put) = send(&app, "PUT", &path, body).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(put["active"], active, "{body}");
        }
    }
}

#[tokio::test]
async fn a_patch_changes_what_it_says() {
    type Check = fn(&Value) -> bool;
    let cases: Vec<(Value, Check)> = vec![
        (
            json!({"op": "replace", "path": "userName", "value": "bob"}),
            |user| user["userName"] == "bob",
        ),
        (
            json!({"op": "Replace", "path": "USERNAME", "value": "bob"}),
            |user| user["userName"] == "bob",
        ),
        (
            json!({"op": "replace", "value": {"username": "bob", "displayName": "B"}}),
            |user| user["userName"] == "bob" && user["active"] == true,
        ),
        // What is not said stays.
        (
            json!({"op": "replace", "path": "name", "value": {"givenName": "Al"}}),
            |user| user["name"]["givenName"] == "Al" && user["name"]["familyName"] == "A",
        ),
        (
            json!({"op": "add", "path": "name.familyName", "value": "B"}),
            |user| user["name"]["givenName"] == "Alice" && user["name"]["familyName"] == "B",
        ),
        // As some providers write it.
        (
            json!({"op": "replace", "value": {"name.familyName": "B"}}),
            |user| user["name"]["familyName"] == "B",
        ),
        (json!({"op": "remove", "path": "name.familyName"}), |user| {
            user["name"]["familyName"].is_null() && user["name"]["givenName"] == "Alice"
        }),
        (json!({"op": "remove", "path": "name"}), |user| {
            user["name"].is_null()
        }),
        (
            json!({"op": "replace", "path": "emails", "value": [{"value": "new@example.com"}]}),
            |user| values(&user["emails"]) == ["new@example.com"],
        ),
        (
            json!({"op": "add", "path": "emails", "value": {"value": "new@example.com"}}),
            |user| {
                values(&user["emails"])
                    == ["work@example.com", "home@example.com", "new@example.com"]
            },
        ),
        // One of them is the primary one (RFC 7643 section 2.4).
        (
            json!({
                "op": "add", "path": "emails",
                "value": [{"value": "new@example.com", "primary": true}],
            }),
            |user| user["emails"][0]["primary"] == false && user["emails"][2]["primary"] == true,
        ),
        (
            json!({"op": "add", "path": "emails", "value": [{"value": "home@example.com"}]}),
            |user| values(&user["emails"]) == ["work@example.com", "home@example.com"],
        ),
        (
            json!({
                "op": "replace", "path": "emails[type eq \"home\"].value",
                "value": "new@example.com",
            }),
            |user| values(&user["emails"]) == ["work@example.com", "new@example.com"],
        ),
        (
            json!({"op": "replace", "path": "Emails[Type EQ \"HOME\"].Primary", "value": "True"}),
            |user| user["emails"][0]["primary"] == false && user["emails"][1]["primary"] == true,
        ),
        (
            json!({
                "op": "replace", "path": "emails[primary eq true]",
                "value": {"value": "new@example.com"},
            }),
            |user| {
                values(&user["emails"]) == ["new@example.com", "home@example.com"]
                    && user["emails"][0]["type"] == "work"
            },
        ),
        (
            json!({
                "op": "add", "path": "emails[type eq \"other\"].value",
                "value": "new@example.com",
            }),
            |user| {
                user["emails"][2]
                    == json!({
                        "value": "new@example.com", "type": "other", "primary": null,
                    })
            },
        ),
        (
            json!({"op": "remove", "path": "emails[type eq \"home\"]"}),
            |user| values(&user["emails"]) == ["work@example.com"],
        ),
        (json!({"op": "remove", "path": "emails"}), |user| {
            user["emails"] == json!([])
        }),
        (
            json!({"op": "replace", "path": "emails", "value": null}),
            |user| user["emails"] == json!([]),
        ),
        // Only the ones that are named.
        (
            json!({
                "op": "remove", "path": "emails",
                "value": [{"value": "home@example.com"}, {"value": "new@example.com"}],
            }),
            |user| values(&user["emails"]) == ["work@example.com"],
        ),
        // Without its value there is nothing left of it.
        (
            json!({"op": "remove", "path": "emails[type eq \"work\"].value"}),
            |user| values(&user["emails"]) == ["home@example.com"],
        ),
        (
            json!({"op": "replace", "path": "emails[type eq \"work\"].value", "value": null}),
            |user| values(&user["emails"]) == ["home@example.com"],
        ),
        // Whoever sends all they know does not mean to change the groups.
        (
            json!({"op": "replace", "value": {"userName": "bob", "groups": [{"value": "g"}]}}),
            |user| user["userName"] == "bob" && user["groups"] == json!([]),
        ),
        // What this server does not keep is no error.
        (
            json!({"op": "replace", "path": "phoneNumbers[type eq \"work\"].value", "value": "1"}),
            |user| user["userName"] == "alice",
        ),
    ];
    for (operation, is_right) in cases {
        let app = app();
        let (path, _) = add(&app, alice()).await;
        let patch = json!({"Operations": [operation]});
        let (status, patched) = send(&app, "PATCH", &path, &patch).await;
        assert_eq!(status, StatusCode::OK, "{operation} {patched}");
        assert!(is_right(&patched), "{operation} {patched}");
        let (_, there) = send(&app, "GET", &path, &Value::Null).await;
        assert_eq!(there, patched, "{operation}");
    }
}

/// All operations of a request count, or none (section 3.5.2).
#[tokio::test]
async fn a_patch_with_an_error_changes_nothing() {
    let app = app();
    let (path, before) = add(&app, alice()).await;
    for (operation, kind) in [
        (
            json!({"op": "replace", "path": "userName", "value": 1}),
            "invalidValue",
        ),
        (
            json!({"op": "replace", "path": "userName", "value": ""}),
            "invalidValue",
        ),
        (json!({"op": "remove", "path": "userName"}), "mutability"),
        (
            json!({"op": "replace", "path": "userName.x", "value": "bob"}),
            "invalidPath",
        ),
        (
            json!({"op": "replace", "path": "name", "value": "Alice"}),
            "invalidValue",
        ),
        (
            json!({"op": "replace", "path": "emails", "value": ["a@example.com"]}),
            "invalidValue",
        ),
        (
            json!({"op": "replace", "path": "emails", "value": [{"type": "work"}]}),
            "invalidValue",
        ),
        (
            json!({"op": "replace", "path": "emails[type eq \"other\"].value", "value": "a"}),
            "noTarget",
        ),
        (
            json!({"op": "replace", "path": "emails[type co \"o\"].value", "value": "a"}),
            "invalidFilter",
        ),
        (
            json!({"op": "replace", "path": "emails[type eq \"work\"", "value": "a"}),
            "invalidPath",
        ),
        // The groups of a user are the business of the group (RFC 7643 section
        // 4.1.2).
        (
            json!({"op": "add", "path": "groups", "value": [{"value": "g"}]}),
            "mutability",
        ),
        (json!({"op": "remove", "path": "Groups"}), "mutability"),
        (
            json!({"op": "replace", "path": "groups[value eq \"g\"].display", "value": "x"}),
            "mutability",
        ),
    ] {
        let first = json!({"op": "replace", "path": "name.givenName", "value": "Al"});
        let patch = json!({"Operations": [first, operation]});
        let (status, answer) = send(&app, "PATCH", &path, &patch).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{operation}");
        assert_eq!(answer["scimType"], kind, "{operation}");
        let (_, there) = send(&app, "GET", &path, &Value::Null).await;
        assert_eq!(there, before, "{operation}");
    }
}
