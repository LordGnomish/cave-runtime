// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The file that the server writes is the one that `cavectl` reads: both by
//! the code that the programs run, with the check in front of the real router
//! of cave-etcd.
#![cfg(unix)]

use crate::asked::{cavectl, run};
use cave_auth::jwt_middleware::{AuthState, make_auth_middleware};
use cave_auth::local_token::LocalToken;
use cave_auth::signing_key::{SigningKey, in_folder};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::runtime::Runtime;

const HOUR: Duration = Duration::from_secs(60 * 60);

/// Serves cave-etcd to whoever has a token of `key`, and returns where.
fn serve(runtime: &Runtime, key: &SigningKey) -> SocketAddr {
    let state = Arc::new(AuthState {
        jwt_secret: key.as_str().into(),
        bypass_paths: vec![],
    });
    runtime.block_on(async {
        let app = cave_etcd::router(cave_etcd::new_state())
            .layer(axum::middleware::from_fn(make_auth_middleware(state)));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        address
    })
}

/// Writes the token that the server at `address` writes at the time `now`, and
/// returns the file it is in.
fn write_token(key: &SigningKey, folder: &Path, address: SocketAddr, now: i64) -> PathBuf {
    let mut token = LocalToken::new(key.clone(), folder, address, HOUR);
    token.keep(now).unwrap();
    token.file().to_owned()
}

#[test]
fn what_the_server_writes_is_what_cavectl_reads() {
    let runtime = Runtime::new().unwrap();
    let home = TempDir::new().unwrap();
    let folder = home.path().join(".cave");
    let (key, _) = in_folder(&folder).unwrap();
    let address = serve(&runtime, &key);
    let server = format!("http://{address}");
    let now = chrono::Utc::now().timestamp();

    write_token(&key, &folder, address, now);
    let put = run(
        &mut cavectl(home.path(), &server),
        &["etcd", "put", "/hello", "world"],
    );
    assert_eq!(put.status.code(), Some(0), "{put:?}");
    let get = run(
        &mut cavectl(home.path(), &server),
        &["etcd", "get", "/hello"],
    );
    assert_eq!(get.status.code(), Some(0), "{get:?}");
    let shown = String::from_utf8(get.stdout).unwrap();
    assert!(shown.contains("world"), "{shown}");

    // One that has ended, and one of an earlier key.
    let elsewhere = TempDir::new().unwrap();
    let (earlier, _) = in_folder(elsewhere.path()).unwrap();
    for (key, time) in [(&key, now - 2 * 3600), (&earlier, now)] {
        let file = write_token(key, &folder, address, time);
        let get = run(
            &mut cavectl(home.path(), &server),
            &["etcd", "get", "/hello"],
        );
        assert_eq!(get.status.code(), Some(3), "{get:?}");
        let message = String::from_utf8(get.stderr).unwrap();
        assert!(message.contains(file.to_str().unwrap()), "{message}");
    }
}
