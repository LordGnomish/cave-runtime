// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! `cavectl apply`, `get`, `describe` and `delete`, run by the program against
//! the router of cave-apiserver.

use cave_apiserver::store::ResourceStore;
use httpmock::MockServer;
use serde_json::{Value, json};
use std::io::Write;
use std::process::{Command, Output, Stdio};
use std::sync::Arc;

const SHOP: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/manifests/shop.yaml");
const ONE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/manifests/one.yaml");

struct Server {
    url: String,
    store: Arc<ResourceStore>,
    _runtime: tokio::runtime::Runtime,
}

/// What a command wrote, and its exit code.
#[derive(Debug)]
struct Said {
    code: i32,
    out: String,
    err: String,
}

impl From<Output> for Said {
    fn from(output: Output) -> Self {
        Self {
            code: output.status.code().unwrap(),
            out: String::from_utf8(output.stdout).unwrap(),
            err: String::from_utf8(output.stderr).unwrap(),
        }
    }
}

impl Said {
    /// What it wrote, when it did what it should.
    #[track_caller]
    fn done(self) -> String {
        assert_eq!((self.code, self.err.as_str()), (0, ""), "{}", self.out);
        self.out
    }
}

fn cavectl(url: &str, args: &[&str], input: &str) -> Said {
    let mut child = Command::new(env!("CARGO_BIN_EXE_cavectl"))
        .env("CAVE_SERVER", url)
        .env("NO_COLOR", "1")
        .env_remove("CAVE_TOKEN")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(input.as_bytes()).unwrap();
    drop(stdin);
    child.wait_with_output().unwrap().into()
}

impl Server {
    fn start() -> Self {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let store = cave_apiserver::new_state();
        let app = cave_apiserver::router(store.clone());
        let url = runtime.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            tokio::spawn(async move { axum::serve(listener, app).await });
            url
        });
        Self {
            url,
            store,
            _runtime: runtime,
        }
    }

    fn run(&self, args: &[&str]) -> Said {
        cavectl(&self.url, args, "")
    }

    fn json(&self, args: &[&str]) -> Value {
        let out = self.run(&[&["--format", "json"], args].concat()).done();
        serde_json::from_str(&out).unwrap()
    }
}

#[test]
fn an_application_is_applied_shown_and_deleted() {
    let server = Server::start();
    let objects = [
        "namespace/shop",
        "configmap/web",
        "secret/web",
        "serviceaccount/web",
        "service/web",
        "deployment.apps/web",
        "cronjob.batch/report",
        "ingress.networking.k8s.io/web",
        "role.rbac.authorization.k8s.io/reader",
        "configmap/extra",
    ];
    let expected: String = objects
        .map(|object| format!("{object} serverside-applied\n"))
        .concat();
    assert_eq!(server.run(&["apply", "-f", SHOP]).done(), expected);
    let version = |of: &Value| of["metadata"]["resourceVersion"].clone();
    let first = server.json(&["get", "deploy", "web", "-n", "shop"]);
    // The second time it changes nothing.
    assert_eq!(server.run(&["apply", "-f", SHOP]).done(), expected);
    let web = server.json(&["get", "deploy", "web", "-n", "shop"]);
    assert_eq!(version(&web), version(&first));

    let pod = &web["spec"]["template"]["spec"];
    assert_eq!(pod["volumes"][0]["configMap"]["defaultMode"], 416);
    assert_eq!(pod["containers"][0]["volumeMounts"][0]["readOnly"], true);
    assert_eq!(pod["containers"][0]["resources"]["requests"]["cpu"], "100m");
    let map = server.json(&["get", "cm", "web", "-n", "shop"]);
    assert_eq!(map["data"]["nginx.conf"], "listen 8080;\nmode 0644;\n");

    let table = server.run(&["get", "deployments", "-n", "shop"]).done();
    let lines: Vec<Vec<&str>> = table
        .lines()
        .map(|l| l.split_whitespace().collect())
        .collect();
    assert_eq!(
        lines[0],
        ["NAME", "READY", "UP-TO-DATE", "AVAILABLE", "AGE"]
    );
    assert_eq!(lines[1][..4], ["web", "0/2", "0", "0"]);
    let table = server.run(&["get", "deploy", "-A", "--wide"]).done();
    assert!(table.starts_with("NAMESPACE   NAME   READY"), "{table}");
    assert!(
        table.contains("nginx:1.29") && table.contains("app=web"),
        "{table}"
    );
    let table = server.run(&["get", "cm/web", "-n", "shop"]).done();
    assert_eq!(table.lines().count(), 2, "{table}");

    let gone = server.run(&["delete", "-f", SHOP]).done();
    assert_eq!(gone.lines().count(), 10, "{gone}");
    assert!(gone.starts_with("namespace \"shop\" deleted\n"), "{gone}");
    assert!(gone.contains("deployment.apps \"web\" deleted from shop namespace\n"));
    // It has waited, so that the name is free again.
    let missing = server.run(&["get", "ns", "shop"]);
    assert_eq!((missing.code, missing.out.as_str()), (4, ""));
    assert!(
        missing.err.contains("namespaces \"shop\" not found"),
        "{missing:?}"
    );
    server.run(&["apply", "-f", SHOP]).done();
}

#[test]
fn a_field_that_somebody_else_has_set_is_a_conflict() {
    let server = Server::start();
    let map = |value: &str| {
        json!({
            "apiVersion": "v1", "kind": "ConfigMap",
            "metadata": { "name": "a" }, "data": { "a": value },
        })
        .to_string()
    };
    let apply = |args: &[&str], value: &str| {
        let args = [&["apply", "-f", "-"], args].concat();
        cavectl(&server.url, &args, &map(value))
    };
    apply(&["--field-manager", "first"], "1").done();
    let refused = apply(&[], "2");
    assert_eq!((refused.code, refused.out.as_str()), (5, ""));
    assert!(
        refused.err.contains("configmap/a") && refused.err.contains("conflict with \"first\""),
        "{refused:?}"
    );
    let dry = apply(&["--force-conflicts", "--dry-run"], "2").done();
    assert_eq!(dry, "configmap/a serverside-applied (server dry run)\n");
    assert_eq!(server.json(&["get", "cm", "a"])["data"]["a"], "1");
    apply(&["--force-conflicts"], "2").done();
    assert_eq!(server.json(&["get", "cm", "a"])["data"]["a"], "2");
}

#[test]
fn the_other_objects_are_applied_when_one_is_refused() {
    let server = Server::start();
    let manifest = "\
apiVersion: v1
kind: ConfigMap
metadata: { name: a }
date: {}
---
apiVersion: v1
kind: Service
metadata: { name: a }
spec: { ports: [{ port: 70000 }] }
---
apiVersion: v1
kind: ConfigMap
metadata: { name: b }
";
    let said = cavectl(&server.url, &["apply", "-f", "-"], manifest);
    assert_eq!(
        (said.code, said.out.as_str()),
        (1, "configmap/b serverside-applied\n")
    );
    assert!(
        said.err
            .contains("spec.ports[0].port: Invalid value: 70000"),
        "{said:?}"
    );
    assert!(
        said.err.contains("unknown field") || said.err.contains(".date"),
        "{said:?}"
    );
    // The message of the server, and not the JSON around it.
    assert!(!said.err.contains("apiVersion"), "{said:?}");
}

#[test]
fn a_manifest_that_is_wrong_is_never_sent() {
    let server = MockServer::start();
    let every = server.mock(|when, then| {
        when.any_request();
        then.status(200).body("{}");
    });
    let good = "apiVersion: v1\nkind: ConfigMap\nmetadata: { name: a, namespace: shop }\n---\n";
    for (bad, why) in [
        ("a: [", "standard input"),
        ("kind: Pod", "without apiVersion"),
        ("apiVersion: v1\nkind: Pod", "without metadata.name"),
        (
            "apiVersion: v2\nkind: Pod\nmetadata: { name: a }",
            "no matches for kind \"Pod\"",
        ),
        (
            "apiVersion: v1\nkind: Pod\nmetadata: { name: a, namespace: b }",
            "--namespace",
        ),
    ] {
        for verb in ["apply", "delete"] {
            let args = [verb, "-f", "-", "-n", "shop"];
            let said = cavectl(&server.base_url(), &args, &format!("{good}{bad}"));
            assert_eq!((said.code, said.out.as_str()), (1, ""), "{bad}: {said:?}");
            assert!(said.err.contains(why), "{bad}: {said:?}");
        }
    }
    let said = cavectl(&server.base_url(), &["apply", "-f", "/no/such/file"], "");
    assert_eq!(said.code, 1);
    assert!(said.err.contains("/no/such/file"), "{said:?}");
    every.assert_calls(0);
}

#[test]
fn a_directory_stands_for_the_manifests_in_it() {
    let server = Server::start();
    let dir = std::env::temp_dir().join(format!("cavectl-manifests-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("README.md"), "no manifest: [").unwrap();
    for name in ["b.yaml", "a.json"] {
        let object =
            json!({ "apiVersion": "v1", "kind": "ConfigMap", "metadata": { "name": name } });
        std::fs::write(dir.join(name), object.to_string()).unwrap();
    }
    let said = server.run(&["apply", "-f", dir.to_str().unwrap()]);
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(
        said.done(),
        "configmap/a.json serverside-applied\nconfigmap/b.yaml serverside-applied\n"
    );
}

#[test]
fn describe_shows_an_object_with_its_events() {
    let server = Server::start();
    server.run(&["apply", "-f", SHOP]).done();
    let shown = server
        .run(&["describe", "deployment", "web", "-n", "shop"])
        .done();
    assert!(shown.starts_with("Name:         web\nNamespace:    shop\nLabels:       app=web\n"));
    assert!(shown.contains("Image:  nginx:1.29"), "{shown}");
    assert!(shown.ends_with("Events:       <none>\n"), "{shown}");

    let uid = server.json(&["get", "deploy", "web", "-n", "shop"])["metadata"]["uid"].clone();
    for (name, uid) in [("mine", uid), ("other", "another".into())] {
        let event = json!({
            "apiVersion": "v1", "kind": "Event",
            "metadata": { "name": name, "namespace": "shop" },
            "involvedObject": { "kind": "Deployment", "name": "web", "namespace": "shop", "uid": uid },
            "type": "Normal", "reason": name, "message": "It was looked at",
        });
        cavectl(&server.url, &["apply", "-f", "-"], &event.to_string()).done();
    }
    let shown = server
        .run(&["describe", "deployment", "web", "-n", "shop"])
        .done();
    assert!(
        shown.contains("Normal   mine") && !shown.contains("other"),
        "{shown}"
    );

    // What is in a secret is not for the screen.
    let shown = server
        .run(&["describe", "secret", "web", "-n", "shop"])
        .done();
    assert!(shown.contains("greeting:  5 bytes"), "{shown}");
    let missing = server.run(&["describe", "secret", "missing"]);
    assert_eq!((missing.code, missing.out.as_str()), (4, ""));
}

#[test]
fn a_list_can_be_of_the_objects_with_a_label() {
    let server = Server::start();
    for (name, tier) in [("a", "front"), ("b", "back")] {
        let map = json!({
            "apiVersion": "v1", "kind": "ConfigMap",
            "metadata": { "name": name, "labels": { "tier": tier } },
        });
        cavectl(&server.url, &["apply", "-f", "-"], &map.to_string()).done();
    }
    let list = server.json(&["get", "cm", "-l", "tier in (back)"]);
    assert_eq!(list["items"].as_array().unwrap().len(), 1);
    assert_eq!(list["items"][0]["metadata"]["name"], "b");
    let none = server.run(&["get", "cm", "-l", "tier=none"]);
    assert_eq!((none.code, none.out.as_str()), (0, ""));
    assert_eq!(none.err, "No resources found in default namespace.\n");
}

#[test]
fn delete_waits_unless_it_is_told_not_to() {
    let server = Server::start();
    let map = json!({
        "apiVersion": "v1", "kind": "ConfigMap",
        "metadata": { "name": "a", "finalizers": ["example.com/wait"] },
    });
    cavectl(&server.url, &["apply", "-f", "-"], &map.to_string()).done();
    let said = server.run(&["delete", "cm", "a", "--no-wait"]).done();
    assert_eq!(said, "configmap \"a\" deleted from default namespace\n");
    assert!(server.json(&["get", "cm", "a"])["metadata"]["deletionTimestamp"].is_string());

    // It ends as soon as the finalizer is gone.
    let store = server.store.clone();
    let finish = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(700));
        let mut map = store.get("ConfigMap", "default", "a").unwrap();
        map.metadata_mut().finalizers.clear();
        store.update(map).unwrap();
    });
    server.run(&["delete", "cm", "a"]).done();
    finish.join().unwrap();
    assert_eq!(server.run(&["get", "cm", "a"]).code, 4);

    assert_eq!(server.run(&["delete", "cm", "a"]).code, 4);
    server
        .run(&["delete", "cm", "a", "--ignore-not-found"])
        .done();
    for wrong in [
        &["delete"][..],
        &["delete", "cm"],
        &["delete", "cm", "a", "-f", ONE],
    ] {
        assert_eq!(server.run(wrong).code, 2, "{wrong:?}");
    }
}

#[test]
fn every_verb_sends_the_token_and_says_what_was_wrong() {
    for (status, code) in [(401, 3), (403, 3), (500, 6)] {
        let server = MockServer::start();
        let refused = server.mock(|when, then| {
            when.header("authorization", "Bearer sample");
            then.status(status)
                .json_body(json!({ "kind": "Status", "message": "the reason" }));
        });
        let verbs: [&[&str]; 4] = [
            &["apply", "-f", ONE],
            &["get", "pods"],
            &["describe", "pod", "a"],
            &["delete", "pod", "a"],
        ];
        for verb in verbs {
            let said = cavectl(
                &server.base_url(),
                &[&["--token", "sample"], verb].concat(),
                "",
            );
            assert_eq!((said.code, said.out.as_str()), (code, ""), "{said:?}");
            assert!(said.err.contains("the reason"), "{said:?}");
        }
        refused.assert_calls(4);
    }
    let said = cavectl("http://127.0.0.1:1", &["apply", "-f", SHOP], "");
    assert_eq!(said.code, 6);
    // Once, and not for each of the ten.
    assert_eq!(said.err.matches("Failed to connect").count(), 1, "{said:?}");
}
