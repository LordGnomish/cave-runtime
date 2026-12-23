// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! `cluster status` and `cluster join`, against a cluster that runs.

use crate::server::{Server, program};
use crate::{init, on};
use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Output;
use tempfile::TempDir;

/// A port for the apiserver whose neighbour for etcd is free as well: it is
/// 4064 below.
fn two_free_ports() -> u16 {
    loop {
        let one = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = one.local_addr().unwrap().port();
        if port > 6000 && TcpListener::bind(("127.0.0.1", port - 4064)).is_ok() {
            return port;
        }
    }
}

struct Cluster {
    home: TempDir,
    folder: PathBuf,
    address: String,
    _server: Server,
}

impl Cluster {
    fn start() -> Self {
        let home = TempDir::new().unwrap();
        let folder = home.path().join("cluster");
        let address = format!("127.0.0.1:{}", two_free_ports());
        init(home.path(), &folder, &address);
        let server = Server::start(on(home.path(), &folder));
        Self {
            home,
            folder,
            address,
            _server: server,
        }
    }

    fn kubeconfig(&self) -> PathBuf {
        self.folder.join("kubeconfig/admin.kubeconfig")
    }

    /// What `cave-runtime cluster …` answers.
    fn asks(&self, arguments: &[&str]) -> Output {
        let mut command = program(self.home.path());
        command.arg("cluster").args(arguments).output().unwrap()
    }

    fn status(&self, kubeconfig: &Path) -> (Option<i32>, String, String) {
        let output = self.asks(&["status", "--kubeconfig", kubeconfig.to_str().unwrap()]);
        let text = |bytes: Vec<u8>| String::from_utf8(bytes).unwrap();
        (
            output.status.code(),
            text(output.stdout),
            text(output.stderr),
        )
    }

    /// The kubeconfig of the administrator without the line for `field`.
    fn without(&self, field: &str) -> PathBuf {
        let text = fs::read_to_string(self.kubeconfig()).unwrap();
        assert!(text.contains(field), "{field}");
        let left = text.lines().filter(|line| !line.contains(field));
        let left: Vec<&str> = left.collect();
        let file = self.home.path().join(format!("without-{field}"));
        fs::write(&file, left.join("\n")).unwrap();
        file
    }
}

/// The value of a line `<name>:   <value>`.
fn line<'a>(output: &'a str, name: &str) -> &'a str {
    let value = output
        .lines()
        .find_map(|line| line.strip_prefix(name)?.strip_prefix(':'));
    value
        .unwrap_or_else(|| panic!("no {name} in {output}"))
        .trim()
}

#[test]
fn the_status_is_asked_as_the_administrator() {
    let cluster = Cluster::start();
    let (code, output, error) = cluster.status(&cluster.kubeconfig());
    assert_eq!(code, Some(0), "{output}{error}");
    assert_eq!(
        line(&output, "Server"),
        format!("https://{}", cluster.address)
    );
    assert!(line(&output, "apiserver").starts_with("200"), "{output}");
    assert!(line(&output, "etcd").starts_with("200"), "{output}");
    assert_eq!(line(&output, "Nodes"), "0");

    let tokens = fs::read(cluster.folder.join("bootstrap-tokens.json")).unwrap();
    let tokens: serde_json::Value = serde_json::from_slice(&tokens).unwrap();
    let token = tokens["tokens"][0]["token"].as_str().unwrap();
    let master = format!("https://{}", cluster.address);
    let worker = cluster.home.path().join("worker");
    let joined = cluster.asks(&[
        "join",
        "--bootstrap-token",
        token,
        "--master-address",
        &master,
        "--node-name",
        "worker-1",
        "--data-dir",
        worker.to_str().unwrap(),
    ]);
    assert!(joined.status.success(), "{joined:?}");
    let (_, output, _) = cluster.status(&cluster.kubeconfig());
    assert_eq!(line(&output, "Nodes"), "1");
}

/// Whoever answers then could be anybody.
#[test]
fn without_an_authority_nothing_is_asked() {
    let cluster = Cluster::start();
    let file = cluster.without("certificate-authority-data");
    let (code, output, error) = cluster.status(&file);
    assert_eq!(code, Some(1), "{output}{error}");
    assert!(error.contains("certificate-authority-data"), "{error}");
    assert!(error.contains(file.to_str().unwrap()), "{error}");
    for asked in ["apiserver:", "etcd:", "Nodes:"] {
        assert!(!output.contains(asked), "{output}");
    }
}

/// Another cluster with the same name at the same address is not this one.
#[test]
fn a_server_with_another_authority_is_not_the_cluster() {
    let cluster = Cluster::start();
    let other = cluster.home.path().join("other");
    init(cluster.home.path(), &other, &cluster.address);
    let (_, output, _) = cluster.status(&other.join("kubeconfig/admin.kubeconfig"));
    for asked in ["apiserver", "etcd"] {
        assert!(line(&output, asked).starts_with("UNREACHABLE"), "{output}");
    }
}
