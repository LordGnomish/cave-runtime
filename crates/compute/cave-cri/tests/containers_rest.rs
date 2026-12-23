// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The HTTP interface with containers that really run. Like the tests in
//! `containers.rs` these need root and an OCI runtime, and say in one line
//! each that they are left out where those are not there.

#![cfg(target_os = "linux")]
#![allow(dead_code)]

#[path = "common/layer.rs"]
mod layer;
#[path = "common/needs.rs"]
mod needs;
#[path = "common/registry.rs"]
mod registry;
#[path = "common/world.rs"]
mod world;

use cave_cri::routes::CriState;
use reqwest::Method;
use serde_json::{json, Value};
use std::sync::Arc;
use tokio::task::JoinHandle;
use world::World;

/// The HTTP interface in front of the engine of a [`World`].
struct Server {
    url: String,
    client: reqwest::Client,
    state: Arc<CriState>,
    task: JoinHandle<()>,
    // Dropped last: it looks whether anything is left.
    world: World,
}

impl Server {
    async fn new(test: &str) -> Option<Self> {
        let world = World::new(test).await?;
        let state = CriState::new(world.engine().clone(), world.dir.join("images"));
        let state = Arc::new(state);
        let mut image = world.shell().await;
        image.reference = "test.example/shell".into();
        state.images.insert(image);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/api/cri", listener.local_addr().unwrap());
        let router = cave_cri::router(state.clone());
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Some(Self {
            url,
            client: reqwest::Client::builder().no_proxy().build().unwrap(),
            state,
            task,
            world,
        })
    }

    async fn call(&self, method: Method, path: &str, body: Option<Value>) -> (u16, Value) {
        let mut request = self.client.request(method, format!("{}{path}", self.url));
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.unwrap();
        let status = response.status().as_u16();
        let text = response.text().await.unwrap();
        let body = serde_json::from_str(&text).unwrap_or(Value::String(text));
        (status, body)
    }

    async fn get(&self, path: &str) -> (u16, Value) {
        self.call(Method::GET, path, None).await
    }

    async fn post(&self, path: &str, body: Option<Value>) -> (u16, Value) {
        self.call(Method::POST, path, body).await
    }

    /// Create a container that runs `script`, and return the path to it.
    async fn create(&self, script: &str) -> (String, Value) {
        self.create_with(script, json!({})).await
    }

    /// The same with the environment `env`.
    async fn create_with(&self, script: &str, env: Value) -> (String, Value) {
        let request = json!({
            "spec": {
                "name": "c", "image": "test.example/shell", "command": [], "args": [script],
                "env": env, "mounts": [], "resources": {}, "labels": {}, "working_dir": null,
                "user": null, "hostname": null, "network_mode": "Bridge", "restart_policy": "Never"
            },
            "cgroup_parent": self.world.request("").cgroup_parent
        });
        let (status, container) = self.post("/containers", Some(request)).await;
        assert_eq!(status, 201, "{container}");
        let path = format!("/containers/{}", container["id"].as_str().unwrap());
        (path, container)
    }

    async fn until_status(&self, path: &str, wanted: &str) -> Value {
        for _ in 0..3000 {
            let (_, container) = self.get(path).await;
            if container["status"] == wanted {
                return container;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!("{path} never was {wanted}");
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[tokio::test]
async fn test_container_create() {
    let Some(server) = Server::new("test_container_create").await else {
        return;
    };
    let (path, container) = server.create("exit 0").await;
    assert_eq!(container["status"], "Created");
    assert!(container["pid"].as_u64().unwrap() > 1);
    let (status, list) = server.get("/containers").await;
    assert_eq!((status, &list[0]["id"]), (200, &container["id"]));
    let (_, events) = server.get("/events").await;
    assert_eq!(events[0]["object_id"], container["id"]);
    assert_eq!(server.get(&path).await.1["status"], "Created");
}

#[tokio::test]
async fn test_container_start() {
    let Some(server) = Server::new("test_container_start").await else {
        return;
    };
    let (path, _) = server.create("echo one; echo two >&2; exit 5").await;
    assert_eq!(server.post(&format!("{path}/start"), None).await.0, 204);

    let ended = server.until_status(&path, "Stopped").await;

    assert_eq!(ended["exit_code"], 5);
    let (_, log) = server.get(&format!("{path}/logs")).await;
    let mut lines: Vec<(&str, &str)> = log
        .as_array()
        .unwrap()
        .iter()
        .map(|line| {
            let text = |name: &str| line[name].as_str().unwrap();
            (text("stream"), text("message"))
        })
        .collect();
    lines.sort();
    assert_eq!(lines, [("stderr", "two"), ("stdout", "one")]);
    let (_, last) = server.get(&format!("{path}/logs?tail=1")).await;
    assert_eq!(last.as_array().unwrap().len(), 1);
    // A second start is a conflict, not a second run.
    assert_eq!(server.post(&format!("{path}/start"), None).await.0, 409);
}

/// A log can be larger than what one wants to have in memory for everybody
/// who reads it: it is sent while it is read.
#[tokio::test]
async fn a_long_log_is_sent_while_it_is_read() {
    use cave_cri::log_v2::{LogWriter, Stream};
    const LINES: usize = 20_000;
    let Some(server) = Server::new("a_long_log_is_sent_while_it_is_read").await else {
        return;
    };
    let (path, container) = server.create("exit 0").await;
    let log = std::path::Path::new(container["log_path"].as_str().unwrap());
    let mut writer = LogWriter::open(log, &Default::default()).unwrap();
    let numbers: String = (0..LINES).map(|n| format!("{n}\n")).collect();
    writer.write(Stream::Stdout, numbers.as_bytes());
    writer.write(Stream::Stderr, b"no ");
    writer.write(Stream::Stderr, b"end");

    for (query, first, count) in [
        ("", 0, LINES + 1),
        ("?format=cri", 0, LINES + 2),
        ("?tail=9", LINES - 7, 8),
        ("?format=cri&tail=9", LINES - 7, 9),
        // Five digits and the end of a line are six bytes.
        ("?tail=9&limit_bytes=12", LINES - 7, 2),
    ] {
        let url = format!("{}{path}/logs{query}", server.url);
        let answer = server.client.get(url).send().await.unwrap();
        assert_eq!(answer.status(), 200);
        assert_eq!(answer.headers()["content-type"], "application/json");
        // Nobody knows its length before it is read.
        assert_eq!(answer.content_length(), None, "{query}");
        let entries: Vec<Value> = answer.json().await.unwrap();
        assert_eq!(entries.len(), count, "{query}");
        assert_eq!(entries[0]["message"], first.to_string());
        assert_eq!(entries[0]["stream"], "stdout");
        assert!(entries[0]["timestamp"].is_string());
        let last = entries.last().unwrap();
        match query {
            "?tail=9&limit_bytes=12" => assert_eq!(last["message"], "19994"),
            _ if query.contains("cri") => {
                assert_eq!(
                    (&last["message"], &last["tag"]),
                    (&json!("end"), &json!("P"))
                );
            }
            _ => assert_eq!(last["message"], "no end"),
        }
    }
    let (status, nothing) = server
        .get(&format!("{path}/logs?until_time=2020-01-01T00:00:00Z"))
        .await;
    assert_eq!((status, nothing), (200, json!([])));
    // What cannot be read has a status that says so.
    let elsewhere = server.world.dir.join("elsewhere.log");
    std::fs::rename(log, &elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, log).unwrap();
    let (status, why) = server.get(&format!("{path}/logs?tail=1")).await;
    assert!(status >= 400, "{status}");
    assert!(
        why.as_str().unwrap().ends_with("it is no ordinary file"),
        "{why}"
    );
}

#[tokio::test]
async fn test_container_stop() {
    let Some(server) = Server::new("test_container_stop").await else {
        return;
    };
    let (path, _) = server.create("exec sleep 1000").await;
    server.post(&format!("{path}/start"), None).await;
    let begin = std::time::Instant::now();
    // Without the timeout in the request it would take 10 seconds.
    let timeout = Some(json!({"timeout": 0}));
    let (status, _) = server.post(&format!("{path}/stop"), timeout).await;
    assert_eq!(status, 204);
    assert!(begin.elapsed() < std::time::Duration::from_secs(9));
    let ended = server.get(&path).await.1;
    assert_eq!(ended["status"], "Stopped");
    assert_eq!(
        (&ended["exit_code"], &ended["signal"]),
        (&json!(137), &json!(9))
    );
    assert!(ended["finished_at"].is_string());
}

#[tokio::test]
async fn test_container_exec() {
    let Some(server) = Server::new("test_container_exec").await else {
        return;
    };
    let (path, _) = server.create("exec sleep 1000").await;
    let request = json!({
        "command": ["sh", "-c", "echo $FROM_IMAGE; exit 3"],
        "env": {}, "working_dir": null, "user": null, "tty": false
    });
    let exec = format!("{path}/exec");
    assert_eq!(server.post(&exec, Some(request.clone())).await.0, 409);
    server.post(&format!("{path}/start"), None).await;
    let (status, result) = server.post(&exec, Some(request)).await;
    assert_eq!(status, 200, "{result}");
    assert_eq!(
        (&result["exit_code"], &result["stdout"]),
        (&json!(3), &json!("yes\n"))
    );
}

#[tokio::test]
async fn test_container_lifecycle() {
    let Some(server) = Server::new("test_container_lifecycle").await else {
        return;
    };
    let (path, _) = server.create("exec sleep 1000").await;
    server.post(&format!("{path}/start"), None).await;
    assert_eq!(server.get(&path).await.1["status"], "Running");
    assert_eq!(server.post(&format!("{path}/pause"), None).await.0, 204);
    assert_eq!(server.get(&path).await.1["status"], "Paused");
    assert_eq!(server.post(&format!("{path}/unpause"), None).await.0, 204);
    let (status, why) = server.call(Method::DELETE, &path, None).await;
    assert_eq!(status, 409, "{why}");
    let signal = Some(json!({"signal": 9}));
    let (status, _) = server.post(&format!("{path}/kill"), signal).await;
    assert_eq!(status, 204);
    assert_eq!(server.until_status(&path, "Stopped").await["signal"], 9);
    assert_eq!(server.call(Method::DELETE, &path, None).await.0, 204);
    assert_eq!(server.get(&path).await.0, 404);
}

#[tokio::test]
async fn test_container_stats() {
    let Some(server) = Server::new("test_container_stats").await else {
        return;
    };
    let (path, container) = server.create("exec sleep 1000").await;
    server.post(&format!("{path}/start"), None).await;
    let (status, stats) = server.get(&format!("{path}/stats")).await;
    assert_eq!((status, &stats["container_id"]), (200, &container["id"]));
    assert!(stats["cgroup"]["memory_current"].as_u64().unwrap() > 0);
    // There is no limit to compare it with, and one look says nothing about
    // the use of the processor over time.
    assert_eq!(
        (&stats["memory_percent"], &stats["cpu_percent"]),
        (&Value::Null, &Value::Null)
    );
    let (_, all) = server.get("/stats/containers").await;
    assert!(
        all[0]["memory"]["usage_bytes"].as_u64().unwrap() > 0,
        "{all}"
    );
    assert!(
        all[0]["cpu"]["usage_core_nano_seconds"].as_u64().unwrap() > 0,
        "{all}"
    );
    let (_, processes) = server.get(&format!("{path}/processes")).await;
    assert_eq!(processes[0]["command"], "sleep 1000");
}

/// What cannot be done is said and not pretended.
#[tokio::test]
async fn what_is_not_there_yet_is_an_error() {
    let Some(server) = Server::new("what_is_not_there_yet_is_an_error").await else {
        return;
    };
    let (path, container) = server.create("exec sleep 1000").await;
    server.post(&format!("{path}/start"), None).await;
    for (call, body, word) in [
        (format!("{path}/checkpoint"), None, "checkpoint"),
        (format!("{path}/attach"), None, "attach"),
        (format!("{path}/exec/stream"), None, "stream"),
        (
            "/network/attach".to_string(),
            Some(json!({"container_id": container["id"], "network_name": "pods"})),
            "network",
        ),
    ] {
        let (status, why) = server.post(&call, body).await;
        assert_eq!(status, 501, "{call}: {why}");
        assert!(why.as_str().unwrap().contains(word), "{call}: {why}");
    }
    let (_, status) = server.get("/status").await;
    let conditions = status["conditions"].as_array().unwrap();
    let by_kind = |kind: &str| conditions.iter().find(|c| c["kind"] == kind).unwrap();
    assert_eq!(by_kind("RuntimeReady")["status"], true);
    assert_eq!(by_kind("NetworkReady")["status"], false);
}

/// The interface alone, for what needs no container and so no root.
async fn interface(dir: &std::path::Path) -> (String, reqwest::Client, JoinHandle<()>) {
    let engine = cave_cri::runtime::ContainerEngine::new(world::options(dir));
    let state = Arc::new(CriState::new(engine, dir.join("images")));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/api/cri", listener.local_addr().unwrap());
    let router = cave_cri::router(state);
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    (url, client, task)
}

/// Not for everybody who may look at containers and registries.
const SECRET: &str = "a word for one";

/// Credentials go in and are used. An answer says for whom they are.
#[tokio::test]
async fn an_answer_has_no_password_that_was_put_in() {
    let dir = tempfile::tempdir().unwrap();
    let (url, client, task) = interface(dir.path()).await;
    for (credentials, name) in [
        (
            json!({"scheme": "Basic", "username": "alice", "password": SECRET}),
            json!("alice"),
        ),
        (
            json!({
                "scheme": "Oauth2", "username": "alice", "password": SECRET, "scope": "",
                "token_url": "https://auth.example.com/token", "service": "registry.example.com"
            }),
            json!("alice"),
        ),
        (json!({"scheme": "Bearer", "token": SECRET}), Value::Null),
        (
            json!({"scheme": "GcpGcr", "access_token": SECRET}),
            Value::Null,
        ),
        (
            json!({"scheme": "AzureAcr", "aad_access_token": SECRET, "tenant": "example"}),
            Value::Null,
        ),
        (
            json!({
                "scheme": "AwsEcr", "access_key_id": "example", "secret_access_key": SECRET,
                "region": "eu-central-1"
            }),
            Value::Null,
        ),
    ] {
        let mut request = credentials.clone();
        request["registry"] = json!("registry.example.com");
        let stored = client.post(format!("{url}/auth/credentials"));
        let stored = stored.json(&request).send().await.unwrap();
        assert_eq!(stored.status(), 204);
        let answer = client.get(format!("{url}/auth/credentials/registry.example.com"));
        let answer: Value = answer.send().await.unwrap().json().await.unwrap();
        let expected = json!({
            "registry": "registry.example.com", "scheme": credentials["scheme"], "username": name
        });
        assert_eq!(answer, expected);
    }
    // As before: what would be tried where nothing is stored.
    let answer = client.get(format!("{url}/auth/credentials/docker.io"));
    let answer: Value = answer.send().await.unwrap().json().await.unwrap();
    assert_eq!(
        (&answer["scheme"], &answer["username"]),
        (&json!("Oauth2"), &Value::Null)
    );
    task.abort();
}

/// Whoever sends something wrong is told where it is and what is expected.
/// What was there is not repeated: it could be in the wrong place.
#[tokio::test]
async fn an_answer_does_not_repeat_what_is_wrong() {
    let dir = tempfile::tempdir().unwrap();
    let (url, client, task) = interface(dir.path()).await;
    let credentials = "/auth/credentials";
    let exec = format!("/containers/{}/exec", uuid::Uuid::nil());
    let account = |password: Value| {
        json!({
            "registry": "registry.example.com", "scheme": "Basic", "username": "alice",
            "password": password
        })
    };
    for (path, body, help) in [
        (credentials, account(json!(4711)), "expected a string"),
        (credentials, account(json!([SECRET])), "expected a string"),
        (
            credentials,
            json!({"registry": "r", "scheme": SECRET}),
            "`Basic`",
        ),
        (credentials, json!(SECRET), "expected"),
        // The value looks like the end of the message.
        (
            credentials,
            json!(format!("x\", expected {SECRET}")),
            "expected",
        ),
        (
            "/containers",
            json!({"spec": {"env": {"PIN": 4711}}}),
            "spec.env.PIN",
        ),
        ("/containers", json!({"spec": {"env": SECRET}}), "spec.env"),
        (
            &exec,
            json!({"command": ["true"], "env": {"PIN": 4711}}),
            "env.PIN",
        ),
        (
            "/images/pull",
            json!({"reference": format!("alice:{SECRET}@registry.example.com/app")}),
            "registry.example.com/app",
        ),
    ] {
        let answer = client.post(format!("{url}{path}")).json(&body).send();
        let answer = answer.await.unwrap();
        assert!(
            answer.status().is_client_error(),
            "{path}: {}",
            answer.status()
        );
        let text = answer.text().await.unwrap();
        assert!(!text.contains(SECRET) && !text.contains("4711"), "{text}");
        assert!(text.contains(help), "{text}");
    }
    task.abort();
}

/// Kubernetes puts secrets into the environment of a container. The program
/// in it needs them, and nobody who looks at the container from outside.
#[tokio::test]
async fn the_values_of_an_environment_are_not_shown() {
    let Some(server) = Server::new("the_values_of_an_environment_are_not_shown").await else {
        return;
    };
    let env = json!({"PASSWORD": SECRET, "EMPTY": ""});
    let script = "echo its length is ${#PASSWORD}; exec sleep 1000";
    let (path, created) = server.create_with(script, env).await;
    let hidden = json!({"PASSWORD": "(not shown)", "EMPTY": "(not shown)"});
    assert_eq!(created["spec"]["env"], hidden);
    server.post(&format!("{path}/start"), None).await;
    let id = created["id"].as_str().unwrap().parse().unwrap();
    server
        .world
        .until_line(id, &format!("its length is {}", SECRET.len()))
        .await;

    let labels = Some(json!({"labels": {"a": "b"}}));
    let (status, updated) = server.call(Method::PUT, &path, labels).await;
    assert_eq!((status, &updated["spec"]["env"]), (200, &hidden));
    assert_eq!(server.get(&path).await.1["spec"]["env"], hidden);
    assert_eq!(server.get("/containers").await.1[0]["spec"]["env"], hidden);
    for path in [
        "/events",
        "/status",
        "/stats",
        "/metrics",
        "/images",
        "/stats/containers",
        &format!("{path}/stats"),
        &format!("{path}/processes"),
        &format!("{path}/logs"),
    ] {
        let (status, answer) = server.get(path).await;
        assert_eq!(status, 200, "{path}: {answer}");
        assert!(!answer.to_string().contains(SECRET), "{path}: {answer}");
    }
    // The engine itself still knows them: a command gets them as well.
    let engine = server.world.engine();
    assert_eq!(engine.state(id).await.unwrap().spec.env["PASSWORD"], SECRET);
}

/// Without root or an OCI runtime the interface answers, and says so.
#[tokio::test]
async fn the_status_says_why_no_container_can_run() {
    let test = "the_status_says_why_no_container_can_run";
    if nix::unistd::geteuid().is_root() {
        needs::left_out(test, "it needs an ordinary user");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (url, client, task) = interface(dir.path()).await;
    let status = client.get(format!("{url}/status")).send().await.unwrap();
    let status: Value = status.json().await.unwrap();
    let ready = &status["conditions"][0];
    assert_eq!(
        (&ready["kind"], &ready["status"]),
        (&json!("RuntimeReady"), &json!(false))
    );
    assert!(
        ready["message"].as_str().unwrap().contains("root"),
        "{ready}"
    );
    let list = client
        .get(format!("{url}/containers"))
        .send()
        .await
        .unwrap();
    assert_eq!(list.status(), 503);
    task.abort();
}
