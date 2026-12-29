// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The apiserver of Kubernetes with an etcd, for the tests that compare with
//! it. `CAVE_K8S_BIN` names the directory of the programs; what is missing
//! there is fetched once. Without the variable these tests are left out.

use rcgen::{CertificateParams, KeyPair};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::Duration;

pub const VERSION: &str = "v1.38.0";
const ETCD: &str = "v3.7.5";

/// The programs, or why they cannot be had.
pub fn programs() -> Result<PathBuf, String> {
    let dir = std::env::var_os("CAVE_K8S_BIN").ok_or("CAVE_K8S_BIN is not set")?;
    let dir = PathBuf::from(dir);
    static ONCE: Mutex<()> = Mutex::new(());
    let _one = ONCE.lock().unwrap_or_else(|e| e.into_inner());
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    for p in [
        "kube-apiserver",
        "kube-scheduler",
        "kube-controller-manager",
    ] {
        if !dir.join(p).exists() {
            let url = format!("https://dl.k8s.io/{VERSION}/bin/linux/amd64/{p}");
            sh(
                &dir,
                &format!(
                    "curl -sSfL -o {p}.part {url} && echo \"$(curl -sSfL {url}.sha256)  {p}.part\" | sha256sum -c --quiet && chmod +x {p}.part && mv {p}.part {p}"
                ),
            )?;
        }
    }
    if !dir.join("etcd").exists() {
        let base = format!("https://github.com/etcd-io/etcd/releases/download/{ETCD}");
        let name = format!("etcd-{ETCD}-linux-amd64");
        sh(
            &dir,
            &format!(
                "curl -sSfLO {base}/{name}.tar.gz && curl -sSfL {base}/SHA256SUMS | grep ' {name}.tar.gz$' | sha256sum -c --quiet && tar xzf {name}.tar.gz --strip-components=1 {name}/etcd && rm {name}.tar.gz"
            ),
        )?;
    }
    Ok(dir)
}

fn sh(dir: &Path, script: &str) -> Result<(), String> {
    let out = Command::new("sh")
        .arg("-ec")
        .arg(script)
        .current_dir(dir)
        .output();
    match out {
        Ok(o) if o.status.success() => Ok(()),
        Ok(o) => Err(String::from_utf8_lossy(&o.stderr).trim().to_string()),
        Err(e) => Err(e.to_string()),
    }
}

/// The programs, or a line that says that `test` is left out.
pub fn programs_for(test: &str) -> Option<PathBuf> {
    match programs() {
        Ok(p) => Some(p),
        Err(why) => {
            println!("LEFT OUT {test}: {why}");
            None
        }
    }
}

pub struct RealServer {
    pub bin: PathBuf,
    pub dir: tempfile::TempDir,
    pub port: u16,
    children: Mutex<Vec<(String, Child)>>,
    token: String,
}

/// A port that nobody has at this moment. Somebody else can take it before the
/// program does that it is for.
fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

impl RealServer {
    /// Starts them, with other ports if somebody has taken one meanwhile.
    pub async fn start(bin: PathBuf) -> Self {
        for _ in 0..4 {
            match Self::with_new_ports(bin.clone()).await {
                Ok(me) => return me,
                Err(why) if why.contains("address already in use") => {
                    println!("once more, with other ports:\n{why}");
                }
                Err(why) => panic!("{why}"),
            }
        }
        panic!("a port was taken each time");
    }

    async fn with_new_ports(bin: PathBuf) -> Result<Self, String> {
        let dir = tempfile::tempdir().unwrap();
        let at = |n: &str| dir.path().join(n).display().to_string();
        let (port, client, peer) = (free_port(), free_port(), free_port());

        // The certificate of the server and the key that signs the tokens of
        // service accounts, made for this run only.
        let key = KeyPair::generate().unwrap();
        let cert = CertificateParams::new(vec!["localhost".into(), "127.0.0.1".into()])
            .unwrap()
            .self_signed(&key)
            .unwrap();
        std::fs::write(at("server.crt"), cert.pem()).unwrap();
        std::fs::write(at("server.key"), key.serialize_pem()).unwrap();
        let signs = KeyPair::generate().unwrap();
        std::fs::write(at("sa.key"), signs.serialize_pem()).unwrap();
        std::fs::write(at("sa.pub"), signs.public_key_pem()).unwrap();
        let token = uuid::Uuid::new_v4().to_string();
        let sched = uuid::Uuid::new_v4().to_string();
        let kcm = uuid::Uuid::new_v4().to_string();
        std::fs::write(
            at("tokens.csv"),
            format!(
                "{token},admin,admin,system:masters\n{sched},system:kube-scheduler,sched\n\
                 {kcm},system:kube-controller-manager,kcm\n"
            ),
        )
        .unwrap();
        for (file, t) in [("admin", &token), ("sched", &sched), ("kcm", &kcm)] {
            let conf = serde_json::json!({"apiVersion": "v1", "kind": "Config", "current-context": "c",
                "clusters": [{"name": "c", "cluster": {"server": format!("https://127.0.0.1:{port}"),
                    "certificate-authority": at("server.crt")}}],
                "users": [{"name": "u", "user": {"token": t}}],
                "contexts": [{"name": "c", "context": {"cluster": "c", "user": "u"}}]});
            std::fs::write(at(&format!("{file}.conf")), conf.to_string()).unwrap();
        }
        let mut me = RealServer {
            bin,
            port,
            children: Mutex::default(),
            token,
            dir,
        };
        let etcd = format!("http://127.0.0.1:{client}");
        let url = format!("http://127.0.0.1:{peer}");
        me.spawn(
            "etcd",
            &[
                "--data-dir",
                &me.path("etcd"),
                "--listen-client-urls",
                &etcd,
                "--advertise-client-urls",
                &etcd,
                "--listen-peer-urls",
                &url,
                "--initial-advertise-peer-urls",
                &url,
                "--initial-cluster",
                &format!("default={url}"),
                "--unsafe-no-fsync",
            ],
        );
        me.spawn(
            "kube-apiserver",
            &[
                "--etcd-servers",
                &etcd,
                "--secure-port",
                &port.to_string(),
                "--bind-address",
                "127.0.0.1",
                "--advertise-address",
                "127.0.0.1",
                // Its own address is not for others here, and 1.38 takes no
                // loopback address for the endpoints of `kubernetes`.
                "--endpoint-reconciler-type",
                "none",
                "--tls-cert-file",
                &me.path("server.crt"),
                "--tls-private-key-file",
                &me.path("server.key"),
                "--service-account-issuer",
                "https://kubernetes.default.svc",
                "--service-account-key-file",
                &me.path("sa.pub"),
                "--service-account-signing-key-file",
                &me.path("sa.key"),
                "--token-auth-file",
                &me.path("tokens.csv"),
                "--authorization-mode",
                "RBAC",
                "--service-cluster-ip-range",
                "10.0.0.0/16",
                "--disable-admission-plugins",
                "ServiceAccount",
                "--max-requests-inflight",
                "2000",
                "--max-mutating-requests-inflight",
                "1000",
            ],
        );
        // It answers before it is ready. The roles and the namespaces of
        // Kubernetes come last, and its controllers end if they begin without.
        let api = me.client();
        let end = tokio::time::Instant::now() + Duration::from_secs(60);
        loop {
            let ask = http::Request::get("/readyz").body(Vec::new()).unwrap();
            let Err(why) = api.request_text(ask).await else {
                return Ok(me);
            };
            if !me.ended().is_empty() || tokio::time::Instant::now() > end {
                return Err(format!(
                    "the apiserver is not ready: {why:?}{}",
                    me.last_words()
                ));
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    /// The programs that do not run any more.
    fn ended(&self) -> Vec<String> {
        let mut children = self.children.lock().unwrap();
        let ended = children
            .iter_mut()
            .filter_map(|(name, child)| child.try_wait().unwrap().map(|_| name.clone()));
        ended.collect()
    }

    /// What each program has said last, and whether it has ended.
    pub fn last_words(&self) -> String {
        let ended = self.ended();
        let mut said = String::new();
        for (name, _) in self.children.lock().unwrap().iter() {
            let state = if ended.contains(name) {
                "has ended"
            } else {
                "runs"
            };
            let log = self.log(name);
            let mut last: Vec<&str> = log.lines().rev().take(12).collect();
            last.reverse();
            said += &format!("\n{name} {state} and said last:\n{}", last.join("\n"));
        }
        said
    }

    pub fn path(&self, name: &str) -> String {
        self.dir.path().join(name).display().to_string()
    }

    /// Starts one of the programs; its output goes to `<name>.log`.
    pub fn spawn(&mut self, name: &str, args: &[&str]) {
        let log = std::fs::File::create(self.path(&format!("{name}.log"))).unwrap();
        let child = Command::new(self.bin.join(name))
            .args(args)
            .stdout(Stdio::null())
            .stderr(log)
            .spawn()
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        self.children
            .get_mut()
            .unwrap()
            .push((name.to_string(), child));
    }

    /// The scheduler and the controllers of Kubernetes. Nobody asks them
    /// anything here, so they have no port: 0 means that they do not listen.
    pub fn spawn_upstream(&mut self) {
        let (sched, kcm) = (self.path("sched.conf"), self.path("kcm.conf"));
        self.spawn(
            "kube-scheduler",
            &[
                "--kubeconfig",
                &sched,
                "--leader-elect=false",
                "--secure-port",
                "0",
            ],
        );
        self.spawn(
            "kube-controller-manager",
            &[
                "--kubeconfig",
                &kcm,
                "--leader-elect=false",
                "--use-service-account-credentials=true",
                "--secure-port",
                "0",
                "--root-ca-file",
                &self.path("server.crt"),
                "--service-account-private-key-file",
                &self.path("sa.key"),
            ],
        );
    }

    pub fn client(&self) -> kube::Client {
        self.client_of("admin")
    }

    /// A client for `admin`, `sched` or `kcm`, each with the rights it has in
    /// Kubernetes.
    pub fn client_of(&self, who: &str) -> kube::Client {
        let text = std::fs::read_to_string(self.path(&format!("{who}.conf"))).unwrap();
        let conf: serde_json::Value = serde_json::from_str(&text).unwrap();
        self.client_with(conf["users"][0]["user"]["token"].as_str().unwrap())
    }

    /// A client for the ServiceAccount `name` in `kube-system`, which is made.
    pub async fn client_of_account(&self, name: &str) -> kube::Client {
        use k8s_openapi::api::authentication::v1::TokenRequest;
        use k8s_openapi::api::core::v1::ServiceAccount;
        let api: kube::Api<ServiceAccount> = kube::Api::namespaced(self.client(), "kube-system");
        let account = super::from(serde_json::json!({"metadata": {"name": name}}));
        super::within(Duration::from_secs(20), "the account is made", || async {
            api.create(&Default::default(), &account).await.is_ok()
        })
        .await;
        let ask: TokenRequest = super::from(serde_json::json!({"spec": {"audiences": []}}));
        let got = api
            .create_token_request(name, &Default::default(), &ask)
            .await
            .unwrap();
        self.client_with(&got.status.unwrap().token.unwrap())
    }

    fn client_with(&self, token: &str) -> kube::Client {
        let mut c = kube::Config::new(format!("https://127.0.0.1:{}", self.port).parse().unwrap());
        let pem = std::fs::read(self.path("server.crt")).unwrap();
        c.root_cert = Some(vec![pem_body(&pem)]);
        c.auth_info.token = Some(token.to_string().into());
        super::kube_client(c)
    }

    pub fn log(&self, name: &str) -> String {
        std::fs::read_to_string(self.path(&format!("{name}.log"))).unwrap_or_default()
    }
}

fn pem_body(pem: &[u8]) -> Vec<u8> {
    use base64::Engine;
    let text: String = std::str::from_utf8(pem)
        .unwrap()
        .lines()
        .filter(|l| !l.starts_with("-----"))
        .collect();
    base64::engine::general_purpose::STANDARD
        .decode(text)
        .unwrap()
}

impl Drop for RealServer {
    fn drop(&mut self) {
        for (_, c) in self.children.get_mut().unwrap().iter_mut().rev() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}
