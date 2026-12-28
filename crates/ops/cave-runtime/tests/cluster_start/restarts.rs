// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What the program has in etcd when it starts again, after SIGKILL and after
//! SIGTERM: what it has answered with 200.

use crate::server::Server;
use crate::{ANY, init, on};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use tempfile::TempDir;
use tokio::runtime::Runtime;

/// Port 2379 of the program, asked with the administrator's certificate.
struct Etcd {
    server: Server,
    runtime: Runtime,
    client: reqwest::Client,
    url: String,
}

impl Etcd {
    fn start(command: Command, folder: &Path) -> Self {
        let server = Server::start(command);
        let output = server.output.lock().unwrap().clone();
        let entries = output
            .lines()
            .map(|line| serde_json::from_str(line).unwrap_or_default());
        let addresses: Vec<String> = entries
            .filter_map(|entry: Value| Some(entry["fields"]["etcd"].as_str()?.to_owned()))
            .collect();
        let [address] = addresses.as_slice() else {
            panic!("no address of etcd in {output}")
        };
        let read = |file: &str| fs::read_to_string(folder.join("pki").join(file)).unwrap();
        let authority = reqwest::Certificate::from_pem(read("ca.crt").as_bytes()).unwrap();
        let identity = read("admin.crt") + &read("admin.key");
        let client = reqwest::Client::builder()
            .use_rustls_tls()
            .no_proxy()
            .tls_built_in_root_certs(false)
            .add_root_certificate(authority)
            .identity(reqwest::Identity::from_pem(identity.as_bytes()).unwrap())
            .timeout(Duration::from_secs(60));
        Self {
            url: format!("https://{address}/api/etcd/v3/"),
            server,
            runtime: Runtime::new().unwrap(),
            client: client.build().unwrap(),
        }
    }

    /// The code and the body of the answer to a request.
    fn ask(&self, path: &str, body: Value) -> (u16, String) {
        let request = self.client.post(self.url.clone() + path).json(&body);
        self.runtime.block_on(async {
            let answer = request.send().await.unwrap();
            (answer.status().as_u16(), answer.text().await.unwrap())
        })
    }

    fn put(&self, key: &str, value: &str) -> (u16, String) {
        let [key, value] = [key, value].map(|text| STANDARD.encode(text));
        self.ask("kv/put", json!({"key": key, "value": value}))
    }

    /// Every key with its value and its revisions, and the revision of the
    /// store.
    fn everything(&self) -> Value {
        let (code, body) = self.ask("kv/range", json!({"key": "AA==", "range_end": "AA=="}));
        assert_eq!(code, 200, "{body}");
        serde_json::from_str(&body).unwrap()
    }

    fn value(&self, key: &str) -> Option<String> {
        let (_, body) = self.ask("kv/range", json!({"key": STANDARD.encode(key)}));
        let body: Value = serde_json::from_str(&body).unwrap();
        let value = serde_json::from_value::<Vec<u8>>(body["kvs"][0]["value"].clone()).ok()?;
        Some(String::from_utf8(STANDARD.decode(value).unwrap()).unwrap())
    }
}

fn a_cluster() -> (TempDir, PathBuf) {
    let home = TempDir::new().unwrap();
    let folder = home.path().join("cluster");
    init(home.path(), &folder, ANY);
    (home, folder)
}

/// Three restarts each. SIGKILL comes with the last answer, so nothing can be
/// written behind it.
#[test]
fn a_cluster_has_what_it_has_answered() {
    for ends in ["KKK", "TTT", "TKT", "KTK"] {
        let (home, folder) = a_cluster();
        let mut before = None;
        for (run, end) in ends.chars().chain(['K']).enumerate() {
            let etcd = Etcd::start(on(home.path(), &folder), &folder);
            if let Some(before) = before {
                assert_eq!(etcd.everything(), before, "{ends}, before run {run}");
            }
            for n in 0..10 {
                assert_eq!(etcd.put("k", &format!("{run}/{n}")).0, 200);
            }
            assert_eq!(etcd.put(&format!("run/{run}"), "x").0, 200);
            before = Some(etcd.everything());
            match end {
                'K' => etcd.server.stop(),
                _ => etcd.server.end_by("TERM", 15),
            };
        }
    }
}

/// There is no start with less than there was. The program says which file it
/// is and what can be done, and leaves everything as it is.
#[test]
fn a_snapshot_that_cannot_be_read_ends_the_program() {
    for store in ["etcd/snapshot.bin", "apiserver/snapshot.json"] {
        let (home, folder) = a_cluster();
        let etcd = Etcd::start(on(home.path(), &folder), &folder);
        etcd.put("k", "value");
        etcd.server.end_by("TERM", 15);
        let file = folder.join(store);
        let mut bytes = fs::read(&file).unwrap();
        let middle = bytes.len() / 2;
        bytes[middle] = !bytes[middle];
        fs::write(&file, &bytes).unwrap();

        let output = Server::refused(on(home.path(), &folder));
        let (folder_of_it, _) = store.split_once('/').unwrap();
        let log = folder.join(folder_of_it).join("wal.log");
        for text in [&file, &log].map(|file| file.to_str().unwrap()) {
            assert!(output.contains(text), "{text} in {output}");
        }
        assert!(output.contains("backup"), "{output}");
        assert_eq!(fs::read(&file).unwrap(), bytes, "{store}");

        // What the program says that can be done.
        fs::rename(&file, home.path().join("away")).unwrap();
        let etcd = Etcd::start(on(home.path(), &folder), &folder);
        assert_eq!(etcd.value("k").as_deref(), Some("value"), "{store}");
    }
}

/// The program on a disk that is soon full: no file can be larger than this many
/// blocks, and to try is an error.
fn on_a_small_disk(home: &Path, folder: &Path) -> Command {
    let mut command = Command::new("sh");
    let inner = on(home, folder);
    command
        .args(["-c", r#"trap "" XFSZ; ulimit -f 256; exec "$0" "$@""#])
        .arg(inner.get_program())
        .args(inner.get_args());
    for (name, value) in inner.get_envs() {
        match value {
            Some(value) => command.env(name, value),
            None => command.env_remove(name),
        };
    }
    command
}

fn is_refused((code, body): &(u16, String)) -> bool {
    *code == 500 && body.contains("not on the disk")
}

/// What does not get to the disk is not answered as done.
#[test]
fn a_disk_that_is_full_is_no_success() {
    let (home, folder) = a_cluster();
    let etcd = Etcd::start(on_a_small_disk(home.path(), &folder), &folder);
    let value = "x".repeat(9_000);
    let answers: Vec<(u16, String)> = (0..60)
        .map(|n| etcd.put(&format!("key/{n:02}"), &value))
        .collect();
    let refused = answers.iter().filter(|answer| is_refused(answer));
    assert!(refused.count() > 10, "{answers:?}");
    etcd.server.stop();

    let etcd = Etcd::start(on(home.path(), &folder), &folder);
    let written = answers
        .iter()
        .enumerate()
        .filter(|(_, (code, _))| *code == 200);
    let written: Vec<usize> = written.map(|(n, _)| n).collect();
    assert!(written.len() > 5, "{written:?}");
    for n in written {
        let there = etcd.value(&format!("key/{n:02}"));
        assert_eq!(there.as_ref(), Some(&value), "key {n}");
    }
}

/// The same for the objects of Kubernetes that come over port 8080, as with
/// `cavectl apply`.
#[test]
fn port_8080_answers_when_an_object_is_on_the_disk() {
    let (home, folder) = a_cluster();
    let path = "/api/v1/namespaces/default/configmaps";
    let token = |server: &Server| fs::read_to_string(server.token_file(&folder)).unwrap();
    let server = Server::start(on_a_small_disk(home.path(), &folder));
    let headers = format!(
        "Authorization: Bearer {}\r\nContent-Type: application/json\r\n",
        token(&server).trim()
    );
    let answers: Vec<(u16, String)> = (0..60)
        .map(|n| {
            let object = json!({
                "apiVersion": "v1", "kind": "ConfigMap",
                "metadata": {"name": format!("of-a-test-{n:02}")},
                "data": {"k": "x".repeat(9_000)},
            });
            server.ask("POST", path, &headers, &object.to_string())
        })
        .collect();
    let refused = answers.iter().filter(|answer| is_refused(answer));
    assert!(refused.count() > 10, "{answers:?}");
    server.stop();

    let server = Server::start(on(home.path(), &folder));
    let token = token(&server);
    let written = answers.iter().enumerate();
    let written: Vec<_> = written.filter(|(_, (code, _))| *code == 201).collect();
    assert!(written.len() > 3, "{answers:?}");
    for (n, _) in written {
        let (code, _) = server.get(&format!("{path}/of-a-test-{n:02}"), Some(token.trim()));
        assert_eq!(code, 200, "object {n}");
    }
}
