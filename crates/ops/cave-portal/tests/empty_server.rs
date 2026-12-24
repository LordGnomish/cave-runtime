// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The pages of a server that has nothing show nothing, and say so.

use axum::{Router, body::Body, http::Request};
use cave_auth::jwt_middleware::JwtClaims;
use cave_portal::admin::{router, state::AdminState};
use std::sync::Arc;
use tower::ServiceExt;

/// Every page with a table or with figures that is about the modules. Pages
/// about the source itself (decisions, manifests, contributions) are not here.
const PAGES: &str = include_str!("empty_server_pages.txt");

fn administrator() -> JwtClaims {
    serde_json::from_value(serde_json::json!({
        "sub": "administrator",
        "email": "administrator@example.com",
        "roles": ["platform_admin"],
        "exp": 4_102_444_800_u64,
    }))
    .expect("claims")
}

async fn page(router: &Router, path: &str) -> String {
    let mut request = Request::get(format!("{path}?tenant_id=acme"))
        .body(Body::empty())
        .unwrap();
    request.extensions_mut().insert(administrator());
    let answer = router.clone().oneshot(request).await.unwrap();
    assert_eq!(answer.status(), 200, "{path}");
    let body = axum::body::to_bytes(answer.into_body(), 1 << 24)
        .await
        .unwrap();
    String::from_utf8(body.to_vec()).unwrap()
}

/// The tables of a page, without the list of the keys that every page has.
fn tables(html: &str) -> Vec<&str> {
    let main = html.split_once("<main").expect("a main part").1;
    let main = main.split_once("</main>").expect("the end of it").0;
    main.split("<table")
        .skip(1)
        .map(|t| t.split("</table>").next().unwrap())
        .collect()
}

#[tokio::test]
async fn a_table_without_rows_says_what_would_stand_there_and_why_it_does_not() {
    let router = router(Arc::new(AdminState::default()));
    let mut wrong = Vec::new();
    let mut looked = 0;
    for path in PAGES.lines().filter(|l| !l.is_empty()) {
        let html = page(&router, path).await;
        for table in tables(&html) {
            looked += 1;
            let body = table.split_once("<tbody").map_or("", |(_, b)| b);
            let rows = body.matches("<tr").count();
            if rows != 1 || !body.contains("Nothing here") || !body.contains("not connected") {
                wrong.push(format!("{path}: {rows} rows: {:.300}", body));
            }
        }
    }
    assert!(looked > 100, "{looked}");
    assert!(wrong.is_empty(), "{}:\n{}", wrong.len(), wrong.join("\n"));
}

/// What stood on the pages of every server: users, members, machines.
#[tokio::test]
async fn nobody_and_nothing_is_made_up() {
    let router = router(Arc::new(AdminState::default()));
    let mut found = Vec::new();
    for path in PAGES.lines().filter(|l| !l.is_empty()) {
        let html = page(&router, path).await;
        for made_up in [
            "mallory",
            "acme-dev",
            "acme.local",
            "etcd-0",
            "10.244.",
            "10.0.0.4",
            "YubiKey",
            "38211",
            "d4ef5c2a",
            "prom-prod",
            "alertmanager-0",
            "fast-ssd",
            "cave-system",
            "mesh-gateway",
            "/etc/prometheus",
            "seeded",
            "fixture",
        ] {
            if html.contains(made_up) {
                found.push(format!("{path}: {made_up}"));
            }
        }
    }
    assert!(found.is_empty(), "{found:#?}");
}

/// A page whose forms and buttons nothing answers says that, and has none.
#[tokio::test]
async fn settings_that_cannot_be_kept_are_not_offered() {
    let router = router(Arc::new(AdminState::default()));
    let settings = PAGES
        .lines()
        .filter(|l| l.starts_with("/admin/auth/") || l.starts_with("/account/"));
    for path in settings {
        let html = page(&router, path).await;
        let main = html.split_once("<main").unwrap().1;
        let main = main.split_once("</main>").unwrap().0;
        assert!(!main.contains(r#"method="post""#), "{path}");
        assert!(main.contains("not connected"), "{path}");
    }
}
