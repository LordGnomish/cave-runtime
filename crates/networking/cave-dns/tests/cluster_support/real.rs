// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The apiserver of Kubernetes with an etcd, on the loopback interface. The
//! keys are made for each start and go with the folder.

use super::programs::{APISERVER, ETCD, Running, get};
use k8s_openapi::api::rbac::v1::{ClusterRole, ClusterRoleBinding, PolicyRule};
use kube::api::{Api, PostParams};
use rustls::pki_types::pem::PemObject as _;
use serde_json::json;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

pub const SERVICE_RANGES: &str = "192.0.2.0/24,2001:db8:1::/112";
/// The name of an account that has only the rights a test gives it.
const SOMEBODY: &str = "somebody";

pub struct RealApi {
    port: u16,
    folder: PathBuf,
    words: [String; 2],
    arguments: Vec<String>,
    apiserver: Option<Running>,
    _etcd: Running,
}

fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

/// A word nobody else knows, for one start.
fn word() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

impl RealApi {
    /// Starts both programs and waits until the apiserver answers.
    pub async fn start(test: &str) -> Result<Self, String> {
        super::choose_cryptography();
        let (etcd, apiserver) = tokio::task::spawn_blocking(|| (get(&ETCD), get(&APISERVER)))
            .await
            .unwrap();
        let (etcd, apiserver) = (etcd?, apiserver?);
        let folder = std::env::temp_dir().join(format!("cave-{test}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
        let result = Self::start_in(&folder, &etcd, &apiserver).await;
        if result.is_err() {
            let _ = std::fs::remove_dir_all(&folder);
        }
        result
    }

    async fn start_in(folder: &Path, etcd: &Path, apiserver: &Path) -> Result<Self, String> {
        let [client, peer, port] = [free_port(), free_port(), free_port()];
        let etcd_url = format!("http://127.0.0.1:{client}");
        let peer_url = format!("http://127.0.0.1:{peer}");
        let etcd = Running::start(
            Command::new(etcd)
                .arg("--data-dir")
                .arg(folder.join("etcd"))
                .args(["--listen-client-urls", &etcd_url])
                .args(["--advertise-client-urls", &etcd_url])
                .args(["--listen-peer-urls", &peer_url])
                .args(["--initial-advertise-peer-urls", &peer_url])
                .args(["--initial-cluster", &format!("default={peer_url}")])
                .arg("--unsafe-no-fsync"),
            folder.join("etcd.log"),
        )?;
        let key = folder.join("accounts.key");
        let made = Command::new("openssl")
            .args(["genrsa", "-out"])
            .arg(&key)
            .arg("2048")
            .output()
            .map_err(|e| format!("openssl: {e}"))?;
        if !made.status.success() {
            return Err("openssl made no key".into());
        }
        let words = [word(), word()];
        let accounts = format!(
            "{},admin,1,system:masters\n{},{SOMEBODY},2\n",
            words[0], words[1]
        );
        let accounts_file = folder.join("accounts.csv");
        std::fs::write(&accounts_file, accounts).map_err(|e| e.to_string())?;
        let in_folder = |name: &str| folder.join(name).display().to_string();
        let arguments = vec![
            apiserver.display().to_string(),
            format!("--etcd-servers={etcd_url}"),
            "--bind-address=127.0.0.1".into(),
            "--advertise-address=203.0.113.250".into(),
            format!("--secure-port={port}"),
            format!("--cert-dir={}", in_folder("certificates")),
            format!("--token-auth-file={}", accounts_file.display()),
            format!("--service-account-key-file={}", key.display()),
            format!("--service-account-signing-key-file={}", key.display()),
            "--service-account-issuer=https://cluster.example.com".into(),
            format!("--service-cluster-ip-range={SERVICE_RANGES}"),
            "--authorization-mode=RBAC".into(),
            "--allow-privileged=true".into(),
        ];
        let mut api = Self {
            port,
            folder: folder.into(),
            words,
            arguments,
            apiserver: None,
            _etcd: etcd,
        };
        api.come_back().await?;
        Ok(api)
    }

    pub fn go_away(&mut self) {
        self.apiserver = None;
    }

    pub async fn come_back(&mut self) -> Result<(), String> {
        let running = Running::start(
            Command::new(&self.arguments[0]).args(&self.arguments[1..]),
            self.folder.join("apiserver.log"),
        )?;
        let start = Instant::now();
        loop {
            // The certificate is there a moment after the start.
            let answer = match self.config(0) {
                Ok(config) => {
                    let client = kube::Client::try_from(config).map_err(|e| e.to_string())?;
                    let request = axum::http::Request::get("/readyz")
                        .body(Vec::new())
                        .unwrap();
                    client
                        .request_text(request)
                        .await
                        .map_err(|e| e.to_string())
                }
                Err(e) => Err(e),
            };
            match answer {
                Ok(_) => break,
                Err(e) if start.elapsed() > Duration::from_secs(60) => {
                    return Err(format!(
                        "the apiserver does not answer: {e}\n{}",
                        running.said()
                    ));
                }
                Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
            }
        }
        self.apiserver = Some(running);
        Ok(())
    }

    pub fn url(&self) -> String {
        format!("https://127.0.0.1:{}", self.port)
    }

    pub fn certificate_file(&self) -> PathBuf {
        self.folder.join("certificates/apiserver.crt")
    }

    fn config(&self, account: usize) -> Result<kube::Config, String> {
        let pem = std::fs::read(self.certificate_file()).map_err(|e| e.to_string())?;
        let certificates: Vec<Vec<u8>> = rustls::pki_types::CertificateDer::pem_slice_iter(&pem)
            .map(|c| c.map(|c| c.to_vec()))
            .collect::<Result<_, _>>()
            .map_err(|e| e.to_string())?;
        let mut config = kube::Config::new(self.url().parse().unwrap());
        config.root_cert = Some(certificates);
        config.auth_info.token = Some(self.words[account].clone().into());
        Ok(config)
    }

    /// May do everything.
    pub fn client(&self) -> kube::Client {
        kube::Client::try_from(self.config(0).unwrap()).unwrap()
    }

    /// May do what `rules` say and nothing else.
    pub async fn client_with(&self, rules: Vec<PolicyRule>) -> kube::Client {
        let admin = self.client();
        let role: ClusterRole = ClusterRole {
            metadata: serde_json::from_value(json!({ "name": SOMEBODY })).unwrap(),
            rules: Some(rules),
            ..Default::default()
        };
        let binding: ClusterRoleBinding = serde_json::from_value(json!({
            "metadata": { "name": SOMEBODY },
            "roleRef": {
                "apiGroup": "rbac.authorization.k8s.io", "kind": "ClusterRole", "name": SOMEBODY,
            },
            "subjects": [{
                "apiGroup": "rbac.authorization.k8s.io", "kind": "User", "name": SOMEBODY,
            }],
        }))
        .unwrap();
        let params = PostParams::default();
        Api::all(admin.clone())
            .create(&params, &role)
            .await
            .unwrap();
        Api::all(admin).create(&params, &binding).await.unwrap();
        kube::Client::try_from(self.config(1).unwrap()).unwrap()
    }

    /// A kubeconfig for programs, with all rights.
    pub fn kubeconfig(&self) -> PathBuf {
        let path = self.folder.join("kubeconfig");
        let config = json!({
            "apiVersion": "v1", "kind": "Config", "current-context": "test",
            "clusters": [{ "name": "test", "cluster": {
                "server": self.url(), "certificate-authority": self.certificate_file(),
            } }],
            "users": [{ "name": "admin", "user": { "token": self.words[0] } }],
            "contexts": [{ "name": "test", "context": { "cluster": "test", "user": "admin" } }],
        });
        std::fs::write(&path, config.to_string()).unwrap();
        path
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }
}

impl Drop for RealApi {
    fn drop(&mut self) {
        self.apiserver = None;
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}
