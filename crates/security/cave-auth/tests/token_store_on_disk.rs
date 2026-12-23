// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Personal and service tokens in a folder: they are there after a restart, and
//! so is their end.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use cave_auth::access::Access;
use cave_auth::tokens::{PATScope, TOKENS, TokenStore};
use cave_core::types::CaveRole;
use tempfile::TempDir;
use uuid::Uuid;

const ALICE: Uuid = Uuid::from_u128(1);

fn open(folder: &Path) -> TokenStore {
    TokenStore::in_folder(folder).expect("a store")
}

async fn personal(store: &TokenStore, scope: PATScope) -> String {
    let roles = vec![CaveRole::Developer];
    let token = store.create_pat(ALICE, "laptop", roles, scope, 1).await;
    token.expect("a token")
}

async fn is_good(store: &TokenStore, token: &str) -> bool {
    store.read(token).await.is_some()
}

#[tokio::test]
async fn a_token_is_there_after_a_restart() {
    let folder = TempDir::new().expect("a folder");
    let store = open(folder.path());
    let full = personal(&store, PATScope::Full).await;
    let limited = personal(&store, PATScope::Limited(vec!["cave-flags:read".into()])).await;
    let service = store
        .create_service_token_with_role("ci", CaveRole::Auditor, vec!["cave-logs:read".into()], 1)
        .await
        .expect("a token");
    drop(store);

    let store = open(folder.path());
    let claims = store.validate_pat(&full).await.expect("good");
    assert_eq!((claims.cave_uid, claims.limits), (ALICE, None));
    assert_eq!(claims.roles, [CaveRole::Developer]);
    let claims = store.validate_pat(&limited).await.expect("good");
    assert_eq!(claims.limits, Some(vec!["cave-flags:read".to_owned()]));
    let claims = store.validate_service_token(&service).await.expect("good");
    assert_eq!(claims.service_name, "ci");
    assert_eq!(claims.role, Some(CaveRole::Auditor));
    assert_eq!(store.list_pats(ALICE).await.len(), 2);
}

#[tokio::test]
async fn the_end_of_a_token_is_there_after_a_restart() {
    let folder = TempDir::new().expect("a folder");
    let store = open(folder.path());
    let [first, second, third] = [
        personal(&store, PATScope::Full).await,
        personal(&store, PATScope::Full).await,
        personal(&store, PATScope::Full).await,
    ];
    let id = |claims: Option<cave_auth::tokens::PatClaims>| claims.expect("good").token_id;
    let revoked = id(store.validate_pat(&first).await);
    assert!(store.revoke_pat(revoked, ALICE).await.expect("kept"));
    let rotated = id(store.validate_pat(&second).await);
    let new = store.rotate_pat(rotated, ALICE).await.expect("kept");
    let new = new.expect("a token");
    let service = store.create_service_token("ci", vec![], 1).await;
    let service = service.expect("a token");
    let claims = store.validate_service_token(&service).await.expect("good");
    assert!(
        store
            .revoke_service_token(claims.token_id)
            .await
            .expect("kept")
    );

    let store = open(folder.path());
    for (token, good) in [
        (&first, false),
        (&second, false),
        (&third, true),
        (&new, true),
        (&service, false),
    ] {
        assert_eq!(is_good(&store, token).await, good);
    }
    store.revoke_all_for_user(ALICE).await.expect("kept");
    let store = open(folder.path());
    assert!(!is_good(&store, &third).await && !is_good(&store, &new).await);
}

/// Two servers can have one folder.
#[tokio::test]
async fn a_change_counts_for_every_store_of_the_folder_at_once() {
    let folder = TempDir::new().expect("a folder");
    let (one, other) = (open(folder.path()), open(folder.path()));
    let token = personal(&one, PATScope::Full).await;
    let claims = other.validate_pat(&token).await.expect("good");
    other
        .set_roles(ALICE, vec![CaveRole::Auditor])
        .await
        .expect("kept");
    let now = one.validate_pat(&token).await.expect("good");
    assert_eq!(now.roles, [CaveRole::Auditor]);
    assert!(
        other
            .revoke_pat(claims.token_id, ALICE)
            .await
            .expect("kept")
    );
    assert!(!is_good(&one, &token).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn changes_at_the_same_time_are_all_kept() {
    let folder = TempDir::new().expect("a folder");
    let stores = [open(folder.path()), open(folder.path())];
    let running: Vec<_> = (0..20)
        .map(|n| {
            let store = stores[n % 2].clone();
            tokio::spawn(async move { personal(&store, PATScope::Full).await })
        })
        .collect();
    let store = open(folder.path());
    for token in running {
        assert!(is_good(&store, &token.await.expect("a token")).await);
    }
    assert_eq!(store.list_pats(ALICE).await.len(), 20);
}

#[tokio::test]
async fn the_file_is_for_its_owner_and_has_no_token_in_it() {
    let home = TempDir::new().expect("a folder");
    let folder = home.path().join("not/there/yet");
    let store = open(&folder);
    let token = personal(&store, PATScope::Full).await;
    let file = folder.join(TOKENS);
    let mode = |path: &Path| fs::metadata(path).expect("there").permissions().mode() & 0o7777;
    assert_eq!((mode(&file), mode(&folder)), (0o600, 0o700));
    let text = fs::read_to_string(&file).expect("text");
    let secret = token.strip_prefix("cave_pat_").expect("the prefix");
    assert!(!text.contains(secret), "{text}");
}

#[tokio::test]
async fn a_file_that_is_not_as_it_was_written_lets_nobody_in() {
    let folder = TempDir::new().expect("a folder");
    let store = open(folder.path());
    let token = personal(&store, PATScope::Full).await;
    let file = folder.path().join(TOKENS);
    let good = fs::read_to_string(&file).expect("text");
    let version = good.replacen("\"version\":1", "\"version\":2", 1);
    assert_ne!(version, good);
    for text in ["", "{}", &good[..good.len() - 2], &version] {
        fs::write(&file, text).expect("written");
        assert!(!is_good(&store, &token).await, "{text}");
        let roles = vec![CaveRole::Developer];
        let new = store.create_pat(ALICE, "t", roles, PATScope::Full, 1).await;
        let reason = new.expect_err("no change to it").to_string();
        assert!(reason.contains(file.to_str().expect("text")), "{reason}");
        assert!(!reason.contains("laptop"), "{reason}");
        assert!(TokenStore::in_folder(folder.path()).is_err(), "{text}");
        assert_eq!(fs::read_to_string(&file).expect("text"), text);
    }
    fs::write(&file, &good).expect("written");
    assert!(is_good(&store, &token).await);
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).expect("changed");
    assert!(!is_good(&store, &token).await);
    assert!(TokenStore::in_folder(folder.path()).is_err());
}

#[tokio::test]
async fn a_token_that_cannot_be_kept_is_not_given_out() {
    let home = TempDir::new().expect("a folder");
    let folder = home.path().join("data");
    let store = open(&folder);
    let token = personal(&store, PATScope::Full).await;
    fs::remove_dir_all(&folder).expect("removed");
    let roles = vec![CaveRole::Developer];
    let new = store.create_pat(ALICE, "t", roles, PATScope::Full, 1).await;
    assert!(new.is_err());
    // With the file the tokens are gone.
    assert!(!is_good(&store, &token).await);
}

/// A use is not a reason to write to the disk every time.
#[tokio::test]
async fn the_last_use_is_kept_to_the_hour() {
    let folder = TempDir::new().expect("a folder");
    let store = open(folder.path());
    let token = personal(&store, PATScope::Full).await;
    assert_eq!(store.list_pats(ALICE).await[0].last_used, None);
    assert!(is_good(&store, &token).await);
    assert!(store.list_pats(ALICE).await[0].last_used.is_some());
    let file = folder.path().join(TOKENS);
    let before = fs::read_to_string(&file).expect("text");
    for _ in 0..3 {
        assert!(is_good(&store, &token).await);
    }
    assert_eq!(fs::read_to_string(&file).expect("text"), before);
}

/// What the front door asks: who has the token, in the form of a session.
#[tokio::test]
async fn a_token_says_who_has_it() {
    let store = TokenStore::new(b"");
    let full = store
        .read(&personal(&store, PATScope::Full).await)
        .await
        .expect("good");
    assert_eq!(full.owner, Some(ALICE));
    assert_eq!(full.claims.sub, ALICE.to_string());
    assert_eq!(full.claims.roles, ["developer"]);
    assert!(full.claims.exp as i64 > chrono::Utc::now().timestamp());
    assert!(Access::Writer.is_for(Some(&full.claims)));
    assert!(!Access::PlatformAdmin.is_for(Some(&full.claims)));
    assert_eq!(full.limits, None);

    let limits = vec!["cave-flags:read".to_owned()];
    let scope = PATScope::Limited(limits.clone());
    let limited = store.read(&personal(&store, scope).await).await;
    let limited = limited.expect("good");
    assert_eq!(limited.limits, Some(limits));
    // No role of the platform comes from it.
    assert!(Access::SignedIn.is_for(Some(&limited.claims)));
    assert!(!Access::Reader.is_for(Some(&limited.claims)));

    let service = store
        .create_service_token_with_role("ci", CaveRole::PlatformViewer, vec![], 1)
        .await;
    let service = store.read(&service.expect("a token")).await.expect("good");
    assert_eq!(
        (service.owner, service.claims.sub.as_str()),
        (None, "service:ci")
    );
    assert!(Access::Reader.is_for(Some(&service.claims)));
    assert!(!Access::Writer.is_for(Some(&service.claims)));

    for other in ["", "cave_pat_", "cave_svc_", "a.b.c", "cave_pat_AAAA"] {
        assert!(store.read(other).await.is_none(), "{other}");
    }
}
