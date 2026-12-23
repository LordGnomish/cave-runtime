// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The etcd and apiserver lines of docs/quickstart.md, run by the program
//! against the routers the server mounts.

use std::process::{Command, Output};

/// Serves the routers of cave-etcd and cave-apiserver on the loopback device,
/// for as long as the runtime lives.
fn serve(runtime: &tokio::runtime::Runtime) -> String {
    runtime.block_on(async {
        let app = cave_etcd::router(cave_etcd::new_state())
            .merge(cave_apiserver::router(cave_apiserver::new_state()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        url
    })
}

fn cavectl(server: &str, args: &[&str]) -> Output {
    let output = Command::new(env!("CARGO_BIN_EXE_cavectl"))
        .env("CAVE_SERVER", server)
        .env_remove("CAVE_TOKEN")
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).unwrap()
}

#[test]
fn what_is_put_is_what_get_shows() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let server = serve(&runtime);
    cavectl(&server, &["etcd", "put", "/hello", "world"]);
    let shown = stdout(&cavectl(&server, &["etcd", "get", "/hello"]));
    assert!(
        shown.contains("/hello") && shown.contains("world"),
        "{shown}"
    );

    let shown = stdout(&cavectl(&server, &["etcd", "get", "/nothing"]));
    assert!(!shown.contains("world"), "{shown}");
}

/// For a script it is what etcd's own JSON API answers: bytes are base-64 text.
#[test]
fn in_json_a_key_and_its_value_are_base_64_text() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let server = serve(&runtime);
    cavectl(&server, &["etcd", "put", "/hello", "world"]);
    let shown = stdout(&cavectl(
        &server,
        &["--format", "json", "etcd", "get", "/hello"],
    ));
    let answer: serde_json::Value = serde_json::from_str(&shown).unwrap();
    assert_eq!(answer["count"], 1);
    assert_eq!(answer["kvs"][0]["key"], "L2hlbGxv");
    assert_eq!(answer["kvs"][0]["value"], "d29ybGQ=");
}

/// The page applies `docs/examples/hello-pod.yaml`.
#[test]
fn a_pod_is_applied_and_listed_in_every_namespace() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let server = serve(&runtime);
    let list = ["apiserver", "get", "pods", "-A"];
    let nothing = cavectl(&server, &list);
    assert_eq!(stdout(&nothing), "");
    assert_eq!(nothing.stderr, b"No resources found\n");

    let pod = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../docs/examples/hello-pod.yaml"
    );
    cavectl(&server, &["apply", "-f", pod]);
    let shown = stdout(&cavectl(&server, &list));
    let row = shown.lines().nth(1).unwrap_or_default();
    assert!(
        row.starts_with("hello       hello   0/1     Pending"),
        "{shown}"
    );

    let json = [&["--format", "json"], &list[..]].concat();
    let shown = stdout(&cavectl(&server, &json));
    assert!(shown.contains("PodList"), "{shown}");
}
