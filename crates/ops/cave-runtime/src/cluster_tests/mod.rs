// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The ports of a cluster and its folder, from the outside: with real files,
//! and with TLS connections on ports of 127.0.0.1 that the system picks.
//!
//! The certificates and keys are made by the tests and are gone after them.

mod defaults;
mod etcd_clients;
mod files;
mod key_exchange;
mod nodes;
// With the helpers of `metrics::tests`, which are there on Linux only.
#[cfg(target_os = "linux")]
mod numbers;
mod objects;
mod peers;
mod restarts;
mod rights;
mod tokens;
mod who;

use crate::cluster::init;
use crate::cluster_runtime::{ClusterRuntime, Ports};
use cave_apiserver::access::Identity;
use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa,
    Issuer, KeyPair, KeyUsagePurpose,
};
use reqwest::{Client, Method};
use serde_json::Value;
use std::fs;
use std::path::Path;
use std::time::Duration;
use tempfile::TempDir;
use x509_parser::pem::parse_x509_pem;

const CLUSTER: &str = "test-cluster";

/// `cluster init` for a cluster of one node, whose ports the system picks.
fn new_cluster(folder: &Path) {
    init(folder, CLUSTER, "127.0.0.1:0", "single", "", 1, false).unwrap();
}

/// What the certificate in the administrator's kubeconfig says.
fn administrator() -> Identity {
    Identity {
        user: "system:admin".into(),
        groups: vec![format!("cave-cluster:{CLUSTER}")],
    }
}

// ── Certificates ─────────────────────────────────────────────────────────────

/// Somebody who signs certificates.
struct Authority {
    /// Its own, in PEM.
    certificate: String,
    key: KeyPair,
}

impl Authority {
    /// The one of the cluster in `folder`.
    fn of(folder: &Path) -> Self {
        let read = |name| fs::read_to_string(folder.join("pki").join(name)).unwrap();
        let key = KeyPair::from_pem(&read("ca.key")).unwrap();
        Self {
            certificate: read("ca.crt"),
            key,
        }
    }

    /// Another one that has the same name and says the same about itself.
    fn like(other: &Self) -> Self {
        let (_, read) = parse_x509_pem(other.certificate.as_bytes()).unwrap();
        let read = read.parse_x509().unwrap();
        let mut params = CertificateParams::default();
        params.distinguished_name = DistinguishedName::new();
        for attribute in read.subject().iter_attributes() {
            let kind: Vec<u64> = attribute.attr_type().iter().unwrap().collect();
            let kind = DnType::from_oid(&kind);
            params
                .distinguished_name
                .push(kind, attribute.as_str().unwrap());
        }
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        let key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        let certificate = params.self_signed(&key).unwrap().pem();
        Self { certificate, key }
    }

    /// A certificate for `user` in `groups` with its key, both in PEM. It is
    /// for a client and good for a day, unless `change` says something else.
    fn certificate(
        &self,
        user: &str,
        groups: &[&str],
        change: impl FnOnce(&mut CertificateParams),
    ) -> String {
        let mut params = CertificateParams::default();
        params.distinguished_name = DistinguishedName::new();
        params.distinguished_name.push(DnType::CommonName, user);
        // rcgen writes one attribute of a kind, so the second is of a kind that
        // it does not know, with the number of an organization.
        let kinds = [
            DnType::OrganizationName,
            DnType::CustomDnType(vec![2, 5, 4, 10]),
        ];
        assert!(groups.len() <= kinds.len());
        for (kind, group) in kinds.into_iter().zip(groups) {
            params.distinguished_name.push(kind, *group);
        }
        params.is_ca = IsCa::ExplicitNoCa;
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
        params.not_before = time::OffsetDateTime::now_utc() - time::Duration::hours(1);
        params.not_after = time::OffsetDateTime::now_utc() + time::Duration::days(1);
        change(&mut params);
        let key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        let issuer = Issuer::from_ca_cert_pem(&self.certificate, &self.key).unwrap();
        let signed = params.signed_by(&key, &issuer);
        signed.unwrap().pem() + &key.serialize_pem()
    }
}

// ── A cluster that runs ──────────────────────────────────────────────────────

/// A cluster of one node in this process.
struct Running {
    folder: TempDir,
    runtime: ClusterRuntime,
    ports: Ports,
}

impl Running {
    async fn new() -> Self {
        let folder = TempDir::new().unwrap();
        new_cluster(folder.path());
        Self::on(folder).await
    }

    /// Starts on a folder that is there.
    async fn on(folder: TempDir) -> Self {
        let runtime = ClusterRuntime::load(Some(folder.path())).await;
        let runtime = runtime.unwrap().expect("a cluster");
        let ports = runtime.clone().open_ports().await.unwrap();
        Self {
            folder,
            runtime,
            ports,
        }
    }

    fn authority(&self) -> Authority {
        Authority::of(self.folder.path())
    }

    /// The certificate `pki/<name>.crt` and its key.
    fn certificate_of(&self, name: &str) -> String {
        let read = |extension: &str| {
            let file = format!("pki/{name}.{extension}");
            fs::read_to_string(self.folder.path().join(file)).unwrap()
        };
        read("crt") + &read("key")
    }

    /// A client that trusts the authority of the cluster and shows `identity`.
    fn client(&self, identity: Option<&str>) -> Client {
        let ca = fs::read(self.folder.path().join("pki/ca.crt")).unwrap();
        client(&ca, identity)
    }

    /// One with the certificate that is in the administrator's kubeconfig.
    fn administrator(&self) -> Client {
        let file = self.folder.path().join("kubeconfig/admin.kubeconfig");
        let text = fs::read_to_string(file).unwrap();
        let config: serde_yaml::Value = serde_yaml::from_str(&text).unwrap();
        let user = &config["users"][0]["user"];
        let decoded = |field: &str| {
            use base64::Engine as _;
            let base64 = base64::engine::general_purpose::STANDARD;
            let bytes = base64.decode(user[field].as_str().unwrap()).unwrap();
            String::from_utf8(bytes).unwrap()
        };
        let identity = decoded("client-certificate-data") + &decoded("client-key-data");
        self.client(Some(&identity))
    }

    fn api(&self, path: &str) -> String {
        format!("https://{}{path}", self.ports.apiserver)
    }

    fn etcd(&self, path: &str) -> String {
        format!("https://{}{path}", self.ports.etcd)
    }
}

fn client(authority: &[u8], identity: Option<&str>) -> Client {
    let mut builder = Client::builder()
        .use_rustls_tls()
        .no_proxy()
        .tls_built_in_root_certs(false)
        .add_root_certificate(reqwest::Certificate::from_pem(authority).unwrap())
        .timeout(Duration::from_secs(20));
    if let Some(identity) = identity {
        let identity = reqwest::Identity::from_pem(identity.as_bytes()).unwrap();
        builder = builder.identity(identity);
    }
    builder.build().unwrap()
}

/// The code and the body of an answer, or why there is none.
type Answer = Result<(u16, Value), String>;

async fn answer(request: reqwest::RequestBuilder) -> Answer {
    let answer = request.send().await.map_err(|e| format!("{e:?}"))?;
    let code = answer.status().as_u16();
    let text = answer.text().await.map_err(|e| format!("{e:?}"))?;
    let body = serde_json::from_str(&text).unwrap_or(Value::String(text));
    Ok((code, body))
}

async fn get(client: &Client, url: &str) -> Answer {
    answer(client.get(url)).await
}

async fn send(client: &Client, method: Method, url: &str, body: &Value) -> Answer {
    answer(client.request(method, url).json(body)).await
}

/// The code of an answer that there has to be.
fn code(answer: Answer) -> u16 {
    answer.expect("an answer").0
}

/// The message in a `Status`.
fn message(answer: Answer) -> String {
    let (code, body) = answer.expect("an answer");
    assert_eq!(body["kind"], "Status", "{code} {body}");
    assert_eq!(body["code"], code, "{body}");
    body["message"].as_str().unwrap().to_owned()
}
