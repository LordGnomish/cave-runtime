// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The key that presigned URLs are signed with: `CAVE_STORE_SECRET`, or else
//! one that the store makes itself.
#![cfg(unix)]

use axum::body::Body;
use axum::http::{Request, StatusCode};
use cave_store::s3::Admitted;
use cave_store::s3::presigned::{self, PresignedUrlParams};
use cave_store::{StoreState, router};
use std::path::Path;
use std::process::{Command, Output};
use std::sync::Arc;
use tempfile::TempDir;
use tower::ServiceExt;

const VARIABLE: &str = "CAVE_STORE_SECRET";

/// The path and query of a URL for `GET bucket/file.txt`, signed with `key`.
fn signed_with(key: &[u8]) -> String {
    let params = PresignedUrlParams {
        bucket: "bucket".into(),
        key: "file.txt".into(),
        method: "GET".into(),
        expires_in_secs: 600,
        access_key: "someone".into(),
        extra_headers: Default::default(),
    };
    presigned::generate("/s3", &params, key).url
}

async fn status(state: &Arc<StoreState>, method: &str, path: &str) -> StatusCode {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .body(Body::from("text"))
        .unwrap();
    router(state.clone())
        .oneshot(request)
        .await
        .unwrap()
        .status()
}

/// A store with the object that [`signed_with`] is about.
async fn with_object() -> Arc<StoreState> {
    let state = StoreState::in_memory();
    for path in ["/s3/bucket", "/s3/bucket/file.txt"] {
        let request = Request::put(path).extension(Admitted);
        let request = request.body(Body::from("text")).unwrap();
        let answer = router(state.clone()).oneshot(request).await.unwrap();
        assert_eq!(answer.status(), StatusCode::OK);
    }
    state
}

#[tokio::test]
async fn a_store_takes_the_urls_it_has_signed_and_no_others() {
    let state = with_object().await;
    let own = signed_with(state.s3_secret_key.as_bytes());
    assert_eq!(status(&state, "GET", &own).await, StatusCode::OK);

    let other = StoreState::in_memory();
    for key in [other.s3_secret_key.as_bytes(), b"", b"some-secret"] {
        let foreign = signed_with(key);
        let answer = status(&state, "GET", &foreign).await;
        assert_eq!(answer, StatusCode::FORBIDDEN);
    }
}

#[tokio::test]
async fn a_url_is_good_until_it_expires() {
    let state = with_object().await;
    let own = signed_with(state.s3_secret_key.as_bytes());
    let (start, rest) = own.split_once("X-Cave-Expires=").unwrap();
    let signature = rest.split_once('&').unwrap().1;
    // Another time than the one that is signed.
    let later = format!("{start}X-Cave-Expires=4102444800&{signature}");
    assert_eq!(status(&state, "GET", &later).await, StatusCode::FORBIDDEN);

    let key = state.s3_secret_key.as_bytes();
    let check = |expires_at: i64| {
        let text = format!("GET\nbucket\nfile.txt\n{expires_at}\nsomeone");
        let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, key);
        let signature = hex::encode(ring::hmac::sign(&key, text.as_bytes()));
        let key = state.s3_secret_key.as_bytes();
        presigned::verify(
            "GET", "bucket", "file.txt", "someone", expires_at, &signature, key,
        )
    };
    let now = chrono::Utc::now().timestamp();
    assert!(check(now + 60).is_ok());
    assert!(check(now - 1).is_err());
}

/// Also run by the two tests below, with a value.
#[tokio::test]
async fn the_key_in_memory_is_the_value_or_a_new_one() {
    let (one, two) = (StoreState::in_memory(), StoreState::in_memory());
    let (one, two) = (one.s3_secret_key.as_str(), two.s3_secret_key.as_str());
    match std::env::var(VARIABLE) {
        Ok(value) => assert_eq!([one, two], [&value, &value]),
        Err(_) => {
            assert_eq!(one.len(), 64);
            assert_ne!(one, two);
        }
    }
}

/// Also run by the two tests below, with a value.
#[tokio::test]
async fn the_key_of_a_folder_is_the_value_or_stays_in_the_folder() {
    let folder = TempDir::new().unwrap();
    let key = || async {
        let state = StoreState::open(folder.path().to_owned()).await.unwrap();
        state.s3_secret_key.as_str().to_owned()
    };
    let (first, second) = (key().await, key().await);
    assert_eq!(first, second);
    let file = folder.path().join("s3-presign.key");
    match std::env::var(VARIABLE) {
        Ok(value) => {
            assert_eq!(first, value);
            assert!(!file.exists());
        }
        Err(_) => assert_eq!(std::fs::read_to_string(&file).unwrap().trim_end(), first),
    }
}

/// A folder whose key is open to others does not open.
#[tokio::test]
async fn a_folder_whose_key_is_refused_does_not_open() {
    use std::os::unix::fs::PermissionsExt;
    if std::env::var_os(VARIABLE).is_some() {
        return;
    }
    let folder = TempDir::new().unwrap();
    let file = folder.path().join("s3-presign.key");
    StoreState::open(folder.path().to_owned()).await.unwrap();
    std::fs::set_permissions(&file, PermissionsExt::from_mode(0o644)).unwrap();
    let Err(reason) = StoreState::open(folder.path().to_owned()).await else {
        panic!("a key that everybody can read is taken");
    };
    assert!(reason.to_string().contains("s3-presign.key"), "{reason}");
}

/// Runs the tests of this file whose name has `key` in it with `value`.
fn with_value(value: &str) -> Output {
    Command::new(Path::new(&std::env::current_exe().unwrap()))
        .args(["the_key_", "--nocapture"])
        .env(VARIABLE, value)
        .output()
        .unwrap()
}

#[test]
fn a_value_of_32_bytes_is_taken() {
    let output = with_value(&"v".repeat(32));
    assert!(output.status.success(), "{output:?}");
}

#[test]
fn a_short_value_stops_the_start() {
    let output = with_value("xyzxyz");
    assert!(!output.status.success());
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(text.contains("CAVE_STORE_SECRET has 6 bytes"), "{text}");
    assert!(!text.contains("xyzxyz"), "{text}");
}

/// A token of the etcd API is not made of what everybody knows.
#[tokio::test]
async fn every_login_gets_another_token() {
    let state = StoreState::in_memory();
    let auth = &state.auth;
    auth.user_add("alice".into(), "a password".into())
        .await
        .unwrap();
    auth.enable().await.unwrap();
    let first = auth.authenticate("alice", "a password").await.unwrap();
    let second = auth.authenticate("alice", "a password").await.unwrap();
    assert_ne!(first, second);
}
