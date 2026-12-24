// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What one writer has under way in the registry has a limit, and an upload
//! that nobody goes on with ends.

use axum::Router;
use axum::body::Body;
use axum::http::Request;
use bytes::Bytes;
use cave_artifacts::harbor::storage::{RegistryStorage, compute_digest};
use cave_artifacts::harbor::{RegistryState, Writer, router};
use futures::{StreamExt, stream};
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tower::ServiceExt;

const NONE: Duration = Duration::ZERO;

struct Registry {
    app: Router,
    storage: Arc<RegistryStorage>,
    folder: TempDir,
}

impl Registry {
    /// Takes layers of 1000 bytes, and 1500 bytes under way.
    fn new() -> Self {
        let folder = TempDir::new().unwrap();
        let storage = RegistryStorage::new(folder.path().to_owned(), 1000).with_under_way(1500);
        let state = Arc::new(RegistryState::with_storage(storage));
        let storage = state.storage.clone();
        Self {
            app: router(state),
            storage,
            folder,
        }
    }

    /// The status and the header `Location`.
    async fn ask(&self, who: &str, method: &str, path: &str, body: Body) -> (u16, String) {
        let request = Request::builder().method(method).uri(path);
        let request = request.extension(Writer(who.into())).body(body).unwrap();
        let answer = self.app.clone().oneshot(request).await.unwrap();
        let place = answer.headers().get("location");
        let place = place.map_or("", |place| place.to_str().unwrap()).to_owned();
        (answer.status().as_u16(), place)
    }

    async fn begin(&self, who: &str) -> String {
        let path = "/v2/a/b/blobs/uploads/";
        let (status, place) = self.ask(who, "POST", path, Body::empty()).await;
        assert_eq!(status, 202);
        place
    }

    async fn send(&self, who: &str, place: &str, length: usize) -> u16 {
        let body = Body::from(vec![7; length]);
        self.ask(who, "PATCH", place, body).await.0
    }

    fn files(&self) -> usize {
        std::fs::read_dir(self.folder.path()).unwrap().count()
    }
}

#[tokio::test]
async fn a_writer_has_so_much_under_way_and_no_more() {
    let registry = Registry::new();
    let first = registry.begin("alice").await;
    let second = registry.begin("alice").await;
    assert_eq!(registry.send("alice", &first, 900).await, 202);
    assert_eq!(registry.send("alice", &second, 601).await, 429);
    // What was refused does not count, and what others have does not either.
    assert_eq!(registry.send("alice", &second, 600).await, 202);
    assert_eq!(registry.send("alice", &second, 1).await, 429);
    let other = registry.begin("bob").await;
    assert_eq!(registry.send("bob", &other, 1000).await, 202);

    // It is not under way any more when it has ended, one way or the other.
    let digest = compute_digest(&[7; 900]);
    let end = format!("{first}?digest={digest}");
    assert_eq!(
        registry.ask("alice", "PUT", &end, Body::empty()).await.0,
        201
    );
    let third = registry.begin("alice").await;
    assert_eq!(registry.send("alice", &third, 900).await, 202);
    assert_eq!(registry.send("alice", &second, 1).await, 429);
    assert_eq!(
        registry
            .ask("alice", "DELETE", &third, Body::empty())
            .await
            .0,
        204
    );
    assert_eq!(registry.send("alice", &second, 400).await, 202);
}

#[tokio::test]
async fn a_writer_has_so_many_uploads_and_no_more() {
    let registry = Registry::new();
    let mut last = String::new();
    for _ in 0..1000 {
        last = registry.begin("alice").await;
    }
    let path = "/v2/a/b/blobs/uploads/";
    assert_eq!(
        registry.ask("alice", "POST", path, Body::empty()).await.0,
        429
    );
    registry.begin("bob").await;
    assert_eq!(
        registry
            .ask("alice", "DELETE", &last, Body::empty())
            .await
            .0,
        204
    );
    registry.begin("alice").await;
}

#[tokio::test]
async fn an_upload_that_nobody_goes_on_with_ends_with_its_file() {
    let registry = Registry::new();
    let place = registry.begin("alice").await;
    assert_eq!(registry.send("alice", &place, 1000).await, 202);
    assert_eq!(
        registry
            .storage
            .end_idle_uploads(Duration::from_secs(60))
            .await,
        0
    );
    assert_eq!(registry.send("alice", &place, 0).await, 202);
    assert_eq!(registry.storage.end_idle_uploads(NONE).await, 1);
    assert_eq!(registry.files(), 0);
    assert_eq!(registry.send("alice", &place, 1).await, 404);
    let next = registry.begin("alice").await;
    assert_eq!(registry.send("alice", &next, 1000).await, 202);
}

#[tokio::test]
async fn an_upload_that_is_going_on_stays() {
    let registry = Registry::new();
    let storage = registry.storage.clone();
    let id = storage.start_upload("a/b").await;
    let first = stream::iter([Ok::<_, ()>(Bytes::from_static(b"first"))]);
    let body = first.chain(stream::pending());
    let sent = {
        let (storage, id) = (storage.clone(), id.clone());
        tokio::spawn(async move { storage.append_upload(&id, body).await.is_ok() })
    };
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(storage.end_idle_uploads(NONE).await, 0);
    // What is left of an upload whose request was given up goes as well.
    sent.abort();
    assert!(sent.await.is_err());
    assert_eq!(registry.files(), 0);
    assert_eq!(storage.end_idle_uploads(Duration::from_secs(60)).await, 1);
}
