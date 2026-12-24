// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! When a token ends, and what ends with it.

mod common;

use cave_vault::token::{CreateTokenParams, TokenStore, VaultToken, parse_duration};
use chrono::Duration;
use common::Vault;
use serde_json::json;

fn params(ttl: &str) -> CreateTokenParams {
    CreateTokenParams {
        ttl: Some(ttl.into()),
        ..Default::default()
    }
}

/// `token` as it is `seconds` later.
fn later(store: &mut TokenStore, token: &VaultToken, seconds: i64) {
    let mut token = store.lookup(&token.id).unwrap().clone();
    token.created_at -= Duration::seconds(seconds);
    token.expires_at = token.expires_at.map(|end| end - Duration::seconds(seconds));
    store.insert_direct(token);
}

#[test]
fn a_token_does_not_live_beyond_its_longest_time() {
    let mut store = TokenStore::default();
    let limits = CreateTokenParams {
        explicit_max_ttl: Some("2h".into()),
        ..params("1h")
    };
    let token = store.create(&limits, None).unwrap();
    later(&mut store, &token, 3000);
    let left = store.renew(&token.id, 7200).unwrap().remaining_ttl();
    assert!((4190..=4200).contains(&left), "{left}");
    // What is left gets shorter with every renewal.
    later(&mut store, &token, 4000);
    let left = store.renew(&token.id, 7200).unwrap().remaining_ttl();
    assert!((190..=200).contains(&left), "{left}");

    // The first time is within it as well.
    let limits = CreateTokenParams {
        explicit_max_ttl: Some("10m".into()),
        ..params("1h")
    };
    let token = store.create(&limits, None).unwrap();
    assert!(token.remaining_ttl() <= 600);
}

#[test]
fn a_renewal_without_a_time_takes_the_one_of_the_token() {
    let mut store = TokenStore::default();
    let token = store.create(&params("10m"), None).unwrap();
    later(&mut store, &token, 300);
    for increment in [0, -5] {
        let left = store.renew(&token.id, increment).unwrap().remaining_ttl();
        assert!((590..=600).contains(&left), "{left}");
    }
}

#[test]
fn a_token_with_a_period_is_renewed_by_it() {
    let mut store = TokenStore::default();
    let limits = CreateTokenParams {
        period: Some("10m".into()),
        ..params("1h")
    };
    let token = store.create(&limits, None).unwrap();
    assert!((590..=600).contains(&token.remaining_ttl()));
    for _ in 0..100 {
        later(&mut store, &token, 500);
        let left = store.renew(&token.id, 9999).unwrap().remaining_ttl();
        assert!((590..=600).contains(&left), "{left}");
    }
    // A longest time that is asked for counts for it too.
    let limits = CreateTokenParams {
        period: Some("10m".into()),
        explicit_max_ttl: Some("15m".into()),
        ..params("1h")
    };
    let token = store.create(&limits, None).unwrap();
    later(&mut store, &token, 500);
    let left = store.renew(&token.id, 0).unwrap().remaining_ttl();
    assert!((390..=400).contains(&left), "{left}");
}

#[test]
fn no_token_lives_longer_than_32_days() {
    let mut store = TokenStore::default();
    let longest = 32 * 24 * 3600;
    for time in ["400d", "9223372036854775807", "9223372036854775807d"] {
        let token = store.create(&params(time), None).unwrap();
        assert!(token.remaining_ttl() <= longest, "{time}");
        assert!(token.max_ttl <= longest, "{time}");
        let left = store.renew(&token.id, i64::MAX).unwrap().remaining_ttl();
        assert!(left <= longest, "{time}");
    }
    assert_eq!(parse_duration("9223372036854775807d"), i64::MAX);
}

#[test]
fn a_child_ends_with_its_parent() {
    let mut store = TokenStore::default();
    let parent = store.create(&params("1h"), None).unwrap();
    let child = store.create(&params("10h"), Some(&parent)).unwrap();
    let grandchild = store.create(&params("20h"), Some(&child)).unwrap();
    assert!(store.use_token(&grandchild.id, None).is_some());

    later(&mut store, &parent, 3601);
    for token in [&parent, &child, &grandchild] {
        assert!(store.lookup(&token.id).is_none());
        assert!(store.lookup_by_accessor(&token.accessor).is_none());
        assert!(store.use_token(&token.id, None).is_none());
        assert!(store.renew(&token.id, 60).is_err());
        assert!(store.create(&params("1h"), Some(token)).is_err());
    }
    assert!(store.list_accessors().is_empty());
}

#[test]
fn a_child_goes_on_if_its_parent_alone_is_revoked() {
    let mut store = TokenStore::default();
    let parent = store.create(&params("1h"), None).unwrap();
    let child = store.create(&params("1h"), Some(&parent)).unwrap();
    let grandchild = store.create(&params("1h"), Some(&child)).unwrap();
    assert!(store.revoke(&parent.id));
    let orphan = store.lookup(&child.id).unwrap();
    assert!(orphan.orphan && orphan.parent.is_none());
    store.revoke_tree(&child.id);
    assert!(store.lookup(&grandchild.id).is_none());
}

#[test]
fn a_long_line_of_children_is_revoked() {
    let mut store = TokenStore::default();
    let first = store.create(&params("1h"), None).unwrap();
    let mut last = first.clone();
    for _ in 0..2_000 {
        last = store.create(&params("1h"), Some(&last)).unwrap();
    }
    assert!(store.lookup(&last.id).is_some());
    store.revoke_tree(&first.id);
    assert!(store.lookup(&last.id).is_none());
    assert!(store.list_accessors().is_empty());
}

#[tokio::test]
async fn a_token_that_revokes_itself_takes_its_children_along() {
    let vault = Vault::open().await;
    let hcl = r#"path "auth/token/*" { capabilities = ["read", "update"] }"#;
    let parent = vault.with_policy("maker", hcl).await;
    let (status, made) = vault
        .ask("POST", "auth/token/create", &parent, json!({}))
        .await;
    assert_eq!(status, 200);
    let child = made["auth"]["client_token"].as_str().unwrap();
    let path = "auth/token/lookup-self";
    assert_eq!(vault.status("GET", path, child, json!({})).await, 200);
    let revoked = vault.status("POST", "auth/token/revoke-self", &parent, json!({}));
    assert_eq!(revoked.await, 200);
    for token in [&parent, child] {
        assert_eq!(vault.status("GET", path, token, json!({})).await, 403);
    }
}
