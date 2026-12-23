// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! A layer goes to a file while it comes in, and has a longest length.

use axum::Router;
use axum::body::Body;
use axum::http::Request;
use bytes::Bytes;
use cave_artifacts::harbor::storage::{RegistryStorage, UploadError, compute_digest};
use cave_artifacts::harbor::{RegistryState, router};
use futures::{StreamExt, stream};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tower::ServiceExt;

const LONGEST: u64 = 1000;

struct Registry {
    app: Router,
    folder: TempDir,
}

/// The status, the header `Location` and the body.
type Answer = (u16, String, Bytes);

impl Registry {
    fn new() -> Self {
        let folder = TempDir::new().unwrap();
        let storage = RegistryStorage::new(folder.path().to_owned(), LONGEST);
        let state = RegistryState {
            storage: Arc::new(storage),
            ..Default::default()
        };
        let app = router(Arc::new(state));
        Self { app, folder }
    }

    async fn ask(&self, method: &str, path: &str, body: Body) -> Answer {
        let request = Request::builder().method(method).uri(path);
        let request = request.body(body).unwrap();
        let answer = self.app.clone().oneshot(request).await.unwrap();
        let status = answer.status().as_u16();
        let place = answer.headers().get("location");
        let place = place.map_or("", |place| place.to_str().unwrap()).to_owned();
        let body = axum::body::to_bytes(answer.into_body(), usize::MAX).await;
        (status, place, body.unwrap())
    }

    async fn begin(&self) -> String {
        let path = "/v2/a/b/blobs/uploads/";
        let (status, place, _) = self.ask("POST", path, Body::empty()).await;
        assert_eq!(status, 202);
        place
    }

    /// The lengths of the files there are.
    fn files(&self) -> Vec<u64> {
        lengths(self.folder.path())
    }
}

fn lengths(folder: &Path) -> Vec<u64> {
    let files = std::fs::read_dir(folder).unwrap();
    let length = |file: std::io::Result<std::fs::DirEntry>| file.unwrap().metadata().unwrap().len();
    files.map(length).collect()
}

/// A body in pieces of 100 bytes, which can end with an error.
fn pieces(count: usize, is_broken: bool) -> Body {
    let good = (0..count).map(|_| Ok(Bytes::from(vec![7; 100])));
    let end = is_broken.then(|| Err(std::io::Error::other("the line is dead")));
    Body::from_stream(stream::iter(good.chain(end)))
}

#[tokio::test]
async fn a_layer_is_a_file() {
    let registry = Registry::new();
    let place = registry.begin().await;
    let sent = registry.ask("PATCH", &place, pieces(4, false)).await;
    assert_eq!(sent.0, 202);
    assert_eq!(registry.files(), [400]);
    let digest = compute_digest(&[7; 1000]);
    let end = format!("{place}?digest={digest}");
    let ended = registry.ask("PUT", &end, pieces(6, false)).await;
    assert_eq!(ended.0, 201);
    assert_eq!(registry.files(), [1000]);

    let path = format!("/v2/a/b/blobs/{digest}");
    let (status, _, pulled) = registry.ask("GET", &path, Body::empty()).await;
    assert_eq!((status, &pulled[..]), (200, &[7; 1000][..]));
    let (status, _, nothing) = registry.ask("HEAD", &path, Body::empty()).await;
    assert_eq!((status, nothing.len()), (200, 0));

    // The same layer again takes no more room, and none after it is deleted.
    let place = registry.begin().await;
    let end = format!("{place}?digest={digest}");
    let ended = registry.ask("PUT", &end, pieces(10, false)).await;
    assert_eq!(ended.0, 201);
    assert_eq!(registry.files(), [1000]);
    let deleted = registry.ask("DELETE", &path, Body::empty()).await;
    assert_eq!(deleted.0, 202);
    assert!(registry.files().is_empty());
}

#[tokio::test]
async fn a_layer_has_a_longest_length() {
    let registry = Registry::new();
    let place = registry.begin().await;
    let too_long = registry.ask("PATCH", &place, pieces(11, false)).await;
    assert_eq!(too_long.0, 413);
    let sent = registry.ask("PATCH", &place, pieces(9, false)).await;
    assert_eq!(sent.0, 202);
    // It is the length of all that has been sent.
    let digest = compute_digest(&[7; 1100]);
    let end = format!("{place}?digest={digest}");
    let too_long = registry.ask("PUT", &end, pieces(2, false)).await;
    assert_eq!(too_long.0, 413);
    let digest = compute_digest(&[7; 1000]);
    let end = format!("{place}?digest={digest}");
    let ended = registry.ask("PUT", &end, pieces(1, false)).await;
    assert_eq!(ended.0, 201);
}

#[tokio::test]
async fn a_piece_that_broke_off_is_sent_again() {
    let registry = Registry::new();
    let place = registry.begin().await;
    assert_eq!(registry.ask("PATCH", &place, pieces(2, false)).await.0, 202);
    assert_eq!(registry.ask("PATCH", &place, pieces(3, true)).await.0, 400);
    assert_eq!(registry.files(), [200]);
    let digest = compute_digest(&[7; 500]);
    let end = format!("{place}?digest={digest}");
    assert_eq!(registry.ask("PUT", &end, pieces(3, false)).await.0, 201);
}

#[tokio::test]
async fn an_upload_that_is_given_up_leaves_nothing() {
    let registry = Registry::new();
    let place = registry.begin().await;
    assert_eq!(registry.ask("PATCH", &place, pieces(2, false)).await.0, 202);
    assert_eq!(registry.ask("DELETE", &place, Body::empty()).await.0, 204);
    assert!(registry.files().is_empty());
    assert_eq!(registry.ask("PATCH", &place, pieces(2, false)).await.0, 404);
}

#[tokio::test]
async fn a_manifest_is_short() {
    let registry = Registry::new();
    let path = "/v2/a/b/manifests/latest";
    let long = Body::from(vec![b' '; (4 << 20) + 1]);
    assert_eq!(registry.ask("PUT", path, long).await.0, 413);
    let good = Body::from(r#"{"schemaVersion":2}"#);
    assert_eq!(registry.ask("PUT", path, good).await.0, 201);
}

/// A request can end in the middle, and its handler with it.
#[tokio::test]
async fn an_upload_ends_with_a_request_that_is_given_up() {
    let folder = tempfile::tempdir().unwrap();
    let storage = RegistryStorage::new(folder.path().to_owned(), 100);
    let id = storage.start_upload("repo").await.unwrap();
    let first = stream::iter([Ok::<_, ()>(Bytes::from_static(b"first"))]);
    let body = first.chain(stream::pending());
    let short = Duration::from_millis(50);
    let sent = tokio::time::timeout(short, storage.append_upload(&id, body)).await;
    assert!(sent.is_err());

    let more = stream::iter([Ok::<_, ()>(Bytes::from_static(b"second"))]);
    let more = storage.append_upload(&id, more).await;
    assert!(matches!(more, Err(UploadError::Unknown)));
    assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 0);
}
