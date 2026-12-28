// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors

use super::*;
use crate::cluster_runtime::apiserver_persist::restore;
use axum::body::Body;
use axum::http::StatusCode;
use axum::routing::{get, post};
use cave_apiserver::resources::Resource;
use serde_json::json;
use tempfile::TempDir;
use tower::ServiceExt;

fn config_map(name: &str) -> Resource {
    let object = json!({
        "apiVersion": "v1",
        "kind": "ConfigMap",
        "metadata": {"name": name, "namespace": "default"},
    });
    serde_json::from_value(object).unwrap()
}

fn names(store: &ResourceStore) -> Vec<String> {
    let objects = store.list("ConfigMap", "default");
    objects.iter().map(|o| o.name().to_owned()).collect()
}

/// A log that cannot be written, in a folder in which there can be no snapshot.
async fn on_a_full_disk(store: &Arc<ResourceStore>) -> (TempDir, ApiserverLog) {
    counted_on_a_full_disk(store, Log::default()).await
}

async fn counted_on_a_full_disk(
    store: &Arc<ResourceStore>,
    numbers: Log,
) -> (TempDir, ApiserverLog) {
    let folder = TempDir::new().unwrap();
    std::fs::write(folder.path().join("apiserver"), "no folder").unwrap();
    let full = OpenOptions::new().append(true).open("/dev/full").await;
    let log = ApiserverLog::on(folder.path(), store.clone(), full.unwrap(), numbers).await;
    (folder, log.unwrap())
}

/// The answer says so, and whoever only reads has one all the same.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn what_is_not_on_the_disk_is_no_success() {
    let store = Arc::new(ResourceStore::new());
    let (folder, log) = on_a_full_disk(&store).await;
    let make = |State(store): State<Arc<ResourceStore>>| async move {
        store.create(config_map("k")).unwrap();
        StatusCode::CREATED
    };
    let refuse = || async { StatusCode::CONFLICT };
    let routes = Router::new()
        .route("/", post(make).get(|| async {}))
        .route("/refused", post(refuse))
        .route("/nothing", post(|| async {}))
        .with_state(store.clone());
    let routes = keeping(routes, store.clone(), Arc::new(log.into()));
    let ask = |method: Method, path: &str| {
        let request = Request::builder().method(method).uri(path);
        routes.clone().oneshot(request.body(Body::empty()).unwrap())
    };
    let made = ask(Method::POST, "/").await.unwrap();
    assert_eq!(made.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let body = axum::body::to_bytes(made.into_body(), 10_000).await;
    let body: serde_json::Value = serde_json::from_slice(&body.unwrap()).unwrap();
    assert_eq!(body["kind"], "Status");
    let message = body["message"].as_str().unwrap();
    assert!(message.contains("is not on the disk"), "{message}");
    let folder = folder.path().to_str().unwrap();
    assert!(!message.contains(folder), "{message}");
    for (method, path, code) in [
        (Method::GET, "/", StatusCode::OK),
        (Method::POST, "/refused", StatusCode::CONFLICT),
        (Method::POST, "/nothing", StatusCode::OK),
    ] {
        assert_eq!(ask(method, path).await.unwrap().status(), code, "{path}");
    }
    assert!(*store.kept().borrow() < store.version());
}

/// It is written when there is room again, also if nothing else changes.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn what_could_not_be_written_is_tried_again() {
    let store = Arc::new(ResourceStore::new());
    let (folder, log) = on_a_full_disk(&store).await;
    store.create(config_map("k")).unwrap();
    let version = store.version();
    assert!(log.is_kept(version).await.is_err());
    // Now there can be a snapshot.
    std::fs::remove_file(folder.path().join("apiserver")).unwrap();
    let mut kept = store.kept();
    kept.wait_for(|kept| *kept == version).await.unwrap();
    log.is_kept(version).await.unwrap();
    let restored = restore(folder.path()).await.unwrap();
    assert_eq!(names(&restored), ["k"]);
}

/// An alert looks at this number.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn what_could_not_be_written_is_counted() {
    let (store, numbers) = (Arc::new(ResourceStore::new()), Log::default());
    let (_folder, log) = counted_on_a_full_disk(&store, numbers.clone()).await;
    assert_eq!(numbers.failures.get(), 0);
    store.create(config_map("k")).unwrap();
    assert!(log.is_kept(store.version()).await.is_err());
    assert!(numbers.failures.get() > 0);
}

/// More has changed at once than the store remembers. A snapshot has it, and
/// that the log lacks it is counted all the same.
#[tokio::test]
async fn a_change_that_is_not_in_the_log_is_counted() {
    let folder = TempDir::new().unwrap();
    let (store, numbers) = (Arc::new(ResourceStore::new()), Log::default());
    let log = ApiserverLog::open(folder.path(), store.clone(), numbers.clone()).await;
    let log = log.unwrap();
    store.create(config_map("first")).unwrap();
    log.is_kept(store.version()).await.unwrap();
    assert_eq!(numbers.failures.get(), 0);
    for n in 0..5000 {
        store.create(config_map(&format!("{n:04}"))).unwrap();
    }
    log.is_kept(store.version()).await.unwrap();
    assert_eq!(numbers.failures.get(), 1);
}

/// There is no run in which nothing is written. The message names the file.
#[tokio::test]
async fn a_log_that_does_not_open_ends_the_start() {
    let folder = TempDir::new().unwrap();
    let path = folder.path().join("apiserver/wal.log");
    std::fs::create_dir_all(&path).unwrap();
    let store = Arc::new(ResourceStore::new());
    let opened = ApiserverLog::open(folder.path(), store, Log::default()).await;
    let error = format!("{:#}", opened.unwrap_err());
    assert!(error.contains(path.to_str().unwrap()), "{error}");
}

/// What was changed after the store was filled, and before there was a log.
#[tokio::test]
async fn what_has_changed_before_the_log_is_in_it() {
    let folder = TempDir::new().unwrap();
    let store = restore(folder.path()).await.unwrap();
    store.create(config_map("early")).unwrap();
    let log = ApiserverLog::open(folder.path(), store.clone(), Log::default()).await;
    log.unwrap().is_kept(store.version()).await.unwrap();
    let restored = restore(folder.path()).await.unwrap();
    assert_eq!(names(&restored), ["early"]);
}

/// More than the store remembers, by their number and by their size. The next
/// changes are in the log again.
#[tokio::test]
async fn a_snapshot_has_what_the_store_does_not_remember() {
    let large = "x".repeat(1_000_000);
    for (many, value) in [(5000, ""), (80, &large[..])] {
        let folder = TempDir::new().unwrap();
        let store = restore(folder.path()).await.unwrap();
        let log = ApiserverLog::open(folder.path(), store.clone(), Log::default()).await;
        let log = log.unwrap();
        for n in 0..many {
            let mut object = serde_json::to_value(config_map(&format!("{n:04}"))).unwrap();
            object["data"] = json!({ "k": value });
            store
                .create(serde_json::from_value(object).unwrap())
                .unwrap();
        }
        assert!(store.all_changes_since(1).is_err());
        log.is_kept(store.version()).await.unwrap();
        store.delete("ConfigMap", "default", "0000").unwrap();
        log.is_kept(store.version()).await.unwrap();
        let restored = restore(folder.path()).await.unwrap();
        assert_eq!(names(&restored), names(&store));
        assert_eq!(names(&restored).len(), many - 1);
    }
}

/// Somebody empties the log to get space back.
#[tokio::test]
async fn a_log_that_somebody_empties_goes_on() {
    let folder = TempDir::new().unwrap();
    let store = restore(folder.path()).await.unwrap();
    let log = ApiserverLog::open(folder.path(), store.clone(), Log::default()).await;
    let log = log.unwrap();
    store.create(config_map("before")).unwrap();
    log.is_kept(store.version()).await.unwrap();
    persist_snapshot(folder.path(), &store).await.unwrap();
    std::fs::write(folder.path().join("apiserver/wal.log"), "").unwrap();
    store.create(config_map("behind")).unwrap();
    log.is_kept(store.version()).await.unwrap();
    let restored = restore(folder.path()).await.unwrap();
    assert_eq!(names(&restored), ["before", "behind"]);
}

/// Nobody waits for a sync of their own.
#[tokio::test(flavor = "multi_thread")]
async fn those_who_wait_at_the_same_time_wait_together() {
    let folder = TempDir::new().unwrap();
    let store = restore(folder.path()).await.unwrap();
    let log = ApiserverLog::open(folder.path(), store.clone(), Log::default()).await;
    let log = log.unwrap();
    let make = |State(store): State<Arc<ResourceStore>>, name: String| async move {
        store.create(config_map(&name)).unwrap();
    };
    let look = |State(store): State<Arc<ResourceStore>>| async move { store.version().to_string() };
    let routes = Router::new().route("/", post(make)).route("/", get(look));
    let log = Arc::new(log.into());
    let routes = keeping(routes.with_state(store.clone()), store.clone(), log);
    let mut all = tokio::task::JoinSet::new();
    for n in 0..200 {
        let request = Request::post("/").body(Body::from(format!("{n:03}")));
        all.spawn(routes.clone().oneshot(request.unwrap()));
    }
    while let Some(answer) = all.join_next().await {
        assert_eq!(answer.unwrap().unwrap().status(), StatusCode::OK);
        assert!(*store.kept().borrow() > 1);
    }
    let restored = restore(folder.path()).await.unwrap();
    assert_eq!(names(&restored).len(), 200);
}

/// Nobody has changed anything with a dry run, whatever others do meanwhile.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_dry_run_is_not_told_that_it_has_changed_something() {
    let store = Arc::new(ResourceStore::new());
    let (_folder, log) = on_a_full_disk(&store).await;
    let somebody_else = |State(store): State<Arc<ResourceStore>>| async move {
        let name = format!("theirs-{}", store.version());
        store.create(config_map(&name)).unwrap();
    };
    let routes = Router::new().route("/", post(somebody_else));
    let log = Arc::new(log.into());
    let routes = keeping(routes.with_state(store.clone()), store, log);
    for (query, code) in [
        ("fieldManager=me&dryRun=All", StatusCode::OK),
        ("dryRun=All&dryRun=", StatusCode::INTERNAL_SERVER_ERROR),
        ("dryRun=", StatusCode::INTERNAL_SERVER_ERROR),
    ] {
        let request = Request::post(format!("/?{query}")).body(Body::empty());
        let answer = routes.clone().oneshot(request.unwrap()).await.unwrap();
        assert_eq!(answer.status(), code, "{query}");
    }
}

/// A disk can take its time, or never answer. The program is alive all the same,
/// and the other nodes hear so; it is not ready.
#[tokio::test]
async fn who_asks_whether_it_is_alive_waits_for_no_disk() {
    let store = Arc::new(ResourceStore::new());
    let (_told, progress) = watch::channel(Progress::default());
    let mut routes = Router::new();
    for path in ["/healthz", "/livez", "/version", "/raft/message", "/readyz"] {
        routes = routes.route(path, get(|| async {}).post(|| async {}));
    }
    let log = Arc::new(ApiserverLog { progress }.into());
    let routes = keeping(routes, store, log);
    let ask = |method: Method, path: &str| {
        let request = Request::builder().method(method).uri(path);
        let answer = routes.clone().oneshot(request.body(Body::empty()).unwrap());
        tokio::time::timeout(Duration::from_millis(200), answer)
    };
    for path in ["/healthz", "/livez", "/version"] {
        assert!(ask(Method::GET, path).await.is_ok(), "{path}");
    }
    assert!(ask(Method::POST, "/raft/message").await.is_ok());
    assert!(ask(Method::GET, "/readyz").await.is_err());
}
