// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! A real `kube-apiserver` with an `etcd`, for one test or for all of them.
//!
//! `CAVE_TEST_KUBE_APISERVER` and `CAVE_TEST_ETCD` name the programs.
//! Nothing is downloaded: where they are not named the tests that need them
//! are left out.

#![allow(dead_code)]

use super::needs;
use kube::config::{AuthInfo, Cluster, Context, KubeConfigOptions, Kubeconfig};
use kube::config::{NamedAuthInfo, NamedCluster, NamedContext};
use kube::{Client, Config};
use rcgen::{
    BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
    KeyUsagePurpose,
};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

pub struct ApiServer {
    dir: tempfile::TempDir,
    ca: Authority,
    children: Vec<Child>,
    pub port: u16,
}

impl Drop for ApiServer {
    fn drop(&mut self) {
        for child in self.children.iter_mut().rev() {
            child.kill().ok();
            child.wait().ok();
        }
    }
}

fn free_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

struct Authority {
    cert: rcgen::Certificate,
    issuer: Issuer<'static, KeyPair>,
}

impl Authority {
    fn new(name: &str) -> Self {
        let mut params = CertificateParams::default();
        params.distinguished_name.push(DnType::CommonName, name);
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        let key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        let cert = params.self_signed(&key).unwrap();
        let issuer = Issuer::new(params, key);
        Self { cert, issuer }
    }

    /// Write `<name>.crt` and `<name>.key` for a user or a server.
    fn sign(&self, dir: &Path, name: &str, user: &str, group: Option<&str>, hosts: &[&str]) {
        let hosts: Vec<String> = hosts.iter().map(|host| host.to_string()).collect();
        let mut params = CertificateParams::new(hosts).unwrap();
        params.distinguished_name.push(DnType::CommonName, user);
        if let Some(group) = group {
            let kind = DnType::OrganizationName;
            params.distinguished_name.push(kind, group);
        }
        params.extended_key_usages = vec![
            ExtendedKeyUsagePurpose::ClientAuth,
            ExtendedKeyUsagePurpose::ServerAuth,
        ];
        let key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        let cert = params.signed_by(&key, &self.issuer).unwrap();
        std::fs::write(dir.join(format!("{name}.crt")), cert.pem()).unwrap();
        std::fs::write(dir.join(format!("{name}.key")), key.serialize_pem()).unwrap();
    }
}

impl ApiServer {
    /// `None`, and a line that says so, where the programs are not there.
    pub async fn start(test: &str) -> Option<Self> {
        let named = |name: &str| std::env::var_os(name).map(PathBuf::from);
        let programs = named("CAVE_TEST_KUBE_APISERVER").zip(named("CAVE_TEST_ETCD"));
        let Some((apiserver, etcd)) = programs else {
            let why = "CAVE_TEST_KUBE_APISERVER and CAVE_TEST_ETCD do not name the programs";
            needs::left_out(test, why);
            return None;
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        let path = path.as_path();
        let ca = Authority::new("test-ca");
        std::fs::write(path.join("ca.crt"), ca.cert.pem()).unwrap();
        let hosts = ["127.0.0.1", "localhost", "10.43.0.1"];
        ca.sign(path, "server", "kube-apiserver", None, &hosts);
        ca.sign(path, "admin", "admin", Some("system:masters"), &[]);
        ca.sign(path, "nobody", "nobody", None, &[]);
        ca.sign(
            path,
            "to-kubelet",
            "apiserver-to-kubelet",
            Some("system:masters"),
            &[],
        );
        let account = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        std::fs::write(path.join("sa.key"), account.serialize_pem()).unwrap();
        std::fs::write(path.join("sa.pub"), account.public_key_pem()).unwrap();

        let (client, peer, port) = (free_port(), free_port(), free_port());
        let log = |name: &str| std::fs::File::create(path.join(name)).unwrap();
        let urls = format!("http://127.0.0.1:{client}");
        let peers = format!("http://127.0.0.1:{peer}");
        let out = log("etcd.log");
        let etcd = Command::new(etcd)
            .arg("--data-dir")
            .arg(path.join("etcd"))
            .args([
                "--listen-client-urls",
                &urls,
                "--advertise-client-urls",
                &urls,
            ])
            .args([
                "--listen-peer-urls",
                &peers,
                "--initial-advertise-peer-urls",
                &peers,
            ])
            .args([
                "--initial-cluster",
                &format!("default={peers}"),
                "--unsafe-no-fsync",
            ])
            .stdout(out.try_clone().unwrap())
            .stderr(out)
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        let mut server = Self {
            dir,
            ca,
            children: vec![etcd],
            port,
        };
        let file = |name: &str| path.join(name).display().to_string();
        let out = log("apiserver.log");
        let child = Command::new(apiserver)
            .args([
                format!("--etcd-servers={urls}"),
                "--bind-address=127.0.0.1".into(),
                "--advertise-address=192.0.2.1".into(),
                "--endpoint-reconciler-type=none".into(),
                format!("--secure-port={port}"),
                format!("--tls-cert-file={}", file("server.crt")),
                format!("--tls-private-key-file={}", file("server.key")),
                format!("--client-ca-file={}", file("ca.crt")),
                format!("--service-account-key-file={}", file("sa.pub")),
                format!("--service-account-signing-key-file={}", file("sa.key")),
                "--service-account-issuer=https://kubernetes.default.svc".into(),
                "--service-cluster-ip-range=10.43.0.0/16".into(),
                "--authorization-mode=Node,RBAC".into(),
                "--enable-admission-plugins=NodeRestriction".into(),
                format!("--kubelet-client-certificate={}", file("to-kubelet.crt")),
                format!("--kubelet-client-key={}", file("to-kubelet.key")),
                "--kubelet-preferred-address-types=InternalIP".into(),
                format!("--cert-dir={}", file("certs")),
            ])
            // A proxy of the environment leads away from here.
            .env_clear()
            .stdout(out.try_clone().unwrap())
            .stderr(out)
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        server.children.push(child);
        let admin = server.client("admin").await;
        let begin = Instant::now();
        loop {
            // The namespace is made by the apiserver when it is ready.
            use k8s_openapi::api::core::v1::Namespace;
            let api: kube::Api<Namespace> = kube::Api::all(admin.clone());
            if api
                .get_opt("default")
                .await
                .is_ok_and(|found| found.is_some())
            {
                break;
            }
            if begin.elapsed() > Duration::from_secs(90) {
                let log = std::fs::read_to_string(server.dir.path().join("apiserver.log"));
                panic!(
                    "the apiserver does not get ready: {}",
                    log.unwrap_or_default()
                );
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        Some(server)
    }

    pub fn file(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// The apiserver all tests of a program share, for as long as one of
    /// them needs it.
    pub async fn shared(test: &str) -> Option<Arc<Self>> {
        static SHARED: Mutex<Weak<ApiServer>> = Mutex::const_new(Weak::new());
        let mut shared = SHARED.lock().await;
        if let Some(server) = shared.upgrade() {
            return Some(server);
        }
        let server = Arc::new(Self::start(test).await?);
        *shared = Arc::downgrade(&server);
        Some(server)
    }

    /// A kubeconfig file for the kubelet of the node `name`.
    pub fn node(&self, name: &str) -> PathBuf {
        let (dir, user) = (self.dir.path(), format!("system:node:{name}"));
        self.ca.sign(dir, name, &user, Some("system:nodes"), &[]);
        self.kubeconfig(name)
    }

    /// A kubeconfig file for `admin` or `nobody`, or a node.
    pub fn kubeconfig(&self, user: &str) -> PathBuf {
        let config = Kubeconfig {
            clusters: vec![NamedCluster {
                name: "test".into(),
                cluster: Some(Cluster {
                    server: Some(format!("https://127.0.0.1:{}", self.port)),
                    certificate_authority: Some(self.file("ca.crt").display().to_string()),
                    ..Default::default()
                }),
                ..Default::default()
            }],
            auth_infos: vec![NamedAuthInfo {
                name: user.into(),
                auth_info: Some(AuthInfo {
                    client_certificate: Some(
                        self.file(&format!("{user}.crt")).display().to_string(),
                    ),
                    client_key: Some(self.file(&format!("{user}.key")).display().to_string()),
                    ..Default::default()
                }),
                ..Default::default()
            }],
            contexts: vec![NamedContext {
                name: "test".into(),
                context: Some(Context {
                    cluster: "test".into(),
                    user: Some(user.into()),
                    ..Default::default()
                }),
                ..Default::default()
            }],
            current_context: Some("test".into()),
            ..Default::default()
        };
        let path = self.file(&format!("{user}.kubeconfig"));
        // Another test may read it just now.
        let new = self.file(&uuid::Uuid::new_v4().to_string());
        std::fs::write(&new, serde_yaml::to_string(&config).unwrap()).unwrap();
        std::fs::rename(new, &path).unwrap();
        path
    }

    pub async fn client(&self, user: &str) -> Client {
        cave_core::tls::install();
        let file = Kubeconfig::read_from(self.kubeconfig(user)).unwrap();
        let config = Config::from_custom_kubeconfig(file, &KubeConfigOptions::default()).await;
        let mut config = config.unwrap();
        // One of the environment is for others.
        config.proxy_url = None;
        Client::try_from(config).unwrap()
    }

    /// Stop the apiserver without a word, or let it go on.
    pub fn pause(&self, paused: bool) {
        let signal = if paused { "-STOP" } else { "-CONT" };
        let pid = self.children[1].id().to_string();
        Command::new("kill").args([signal, &pid]).status().unwrap();
    }
}
