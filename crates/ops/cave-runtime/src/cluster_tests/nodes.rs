// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! A new node: how it gets a certificate, what that says, and what it is good
//! for.

use super::{Running, code, get, message, send};
use crate::cluster::join;
use crate::cluster_runtime::is_node_name;
use rcgen::{
    CertificateParams, DnType, ExtendedKeyUsagePurpose, KeyPair, KeyUsagePurpose,
    PublicKeyData as _,
};
use reqwest::Method;
use rustls::pki_types::{CertificateDer, pem::PemObject as _};
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use tempfile::TempDir;
use x509_parser::extensions::ParsedExtension;
use x509_parser::prelude::{FromDer, X509Certificate};

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o7777
}

/// `cluster join` with the token of `cluster`, into `folder`.
async fn joined(cluster: &Running, folder: &Path, name: &str) -> anyhow::Result<()> {
    let token = &cluster.runtime.bootstrap_tokens[0];
    join(folder, token, &cluster.api(""), name, None).await
}

#[tokio::test]
async fn a_new_node_has_its_own_object_and_nothing_else() {
    let cluster = Running::new().await;
    let tmp = TempDir::new().unwrap();
    let folder = tmp.path().join("worker");
    joined(&cluster, &folder, "worker-1").await.unwrap();
    for (path, expected) in [("", 0o700), ("kubelet", 0o700), ("kubelet/tls.key", 0o600)] {
        assert_eq!(mode(&folder.join(path)), expected, "{path:?}");
    }
    let other = tmp.path().join("other");
    joined(&cluster, &other, "worker-2").await.unwrap();

    let read = |name| fs::read_to_string(folder.join("kubelet").join(name)).unwrap();
    let node = cluster.client(Some(&(read("tls.crt") + &read("tls.key"))));
    let own = cluster.api("/api/v1/nodes/worker-1");
    let (status, object) = get(&node, &own).await.unwrap();
    assert_eq!(
        (status, &object["metadata"]["name"]),
        (200, &json!("worker-1"))
    );
    for path in [
        "/api/v1/nodes/worker-2",
        "/api/v1/nodes/worker-3",
        "/api/v1/nodes",
        "/api/v1/namespaces/default/secrets",
        "/api/v1/cluster/members",
    ] {
        let refused = get(&node, &cluster.api(path)).await;
        assert_eq!(refused.as_ref().unwrap().0, 403, "{path}");
        let message = message(refused);
        assert!(message.contains("\"system:node:worker-1\""), "{message}");
    }
    // An object with the name of another node would be that of the other.
    let nodes = cluster.api("/api/v1/nodes");
    for (name, expected) in [("worker-1", 409), ("worker-3", 403)] {
        let mut object = object.clone();
        object["metadata"]["name"] = name.into();
        object["metadata"]["resourceVersion"] = Value::Null;
        let answer = send(&node, Method::POST, &nodes, &object).await;
        assert_eq!(code(answer), expected, "{name}");
    }
    assert_eq!(code(get(&node, &cluster.etcd("/healthz")).await), 403);
}

/// Who asks for a certificate gets one for the key and the name of the node,
/// whatever else stands in the request.
#[tokio::test]
async fn a_certificate_says_which_node_it_is_and_no_more() {
    let cluster = Running::new().await;
    let key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
    let hosts = vec![
        "localhost".to_string(),
        "127.0.0.1".into(),
        "*.example.com".into(),
    ];
    let mut wanted = CertificateParams::new(hosts).unwrap();
    let name = &mut wanted.distinguished_name;
    name.push(DnType::CommonName, "system:admin");
    name.push(DnType::OrganizationName, "system:masters");
    wanted.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    wanted.extended_key_usages = vec![
        ExtendedKeyUsagePurpose::ServerAuth,
        ExtendedKeyUsagePurpose::Any,
        ExtendedKeyUsagePurpose::CodeSigning,
    ];
    let request = wanted.serialize_request(&key).unwrap().pem().unwrap();
    let body = json!({
        "token": cluster.runtime.bootstrap_tokens[0], "node_name": "worker-1",
        "csr_pem": request, "usage": "kubelet-client",
    });
    let url = cluster.api("/api/v1/certificatesigningrequests");
    let answer = send(&cluster.client(None), Method::POST, &url, &body).await;
    let (status, signed) = answer.unwrap();
    assert_eq!(status, 200, "{signed}");
    let signed = signed["certificate"].as_str().unwrap();

    let der = CertificateDer::from_pem_slice(signed.as_bytes()).unwrap();
    let (_, certificate) = X509Certificate::from_der(&der).unwrap();
    assert_eq!(
        certificate.subject().to_string(),
        "CN=system:node:worker-1, O=system:nodes"
    );
    assert_eq!(certificate.public_key().raw, key.subject_public_key_info());
    let mut extensions: Vec<String> = vec![];
    for extension in certificate.extensions() {
        extensions.push(match extension.parsed_extension() {
            ParsedExtension::BasicConstraints(constraints) => format!("ca {}", constraints.ca),
            ParsedExtension::KeyUsage(usage) => format!("usage {usage}"),
            ParsedExtension::ExtendedKeyUsage(usage) => {
                assert!(usage.client_auth && !usage.any && !usage.server_auth);
                assert!(!usage.code_signing && usage.other.is_empty());
                "for a client".into()
            }
            ParsedExtension::SubjectKeyIdentifier(_) => continue,
            other => panic!("{other:?}"),
        });
    }
    extensions.sort();
    let expected = [
        "ca false",
        "for a client",
        "usage Digital Signature, Key Encipherment",
    ];
    assert_eq!(extensions, expected);
    let year = time::Duration::days(365);
    let good_for = certificate.validity().not_after.to_datetime() - time::OffsetDateTime::now_utc();
    assert!(good_for <= year, "{good_for}");

    // It is no certificate for a server, so nobody takes it for one of the
    // ports of the cluster.
    assert!(
        code(
            get(
                &cluster.client(Some(&(signed.to_owned() + &key.serialize_pem()))),
                &cluster.api("/healthz")
            )
            .await
        ) == 200
    );
}

#[tokio::test]
async fn a_node_has_a_name_that_kubernetes_takes() {
    let cluster = Running::new().await;
    let nobody = cluster.client(None);
    let request = CertificateParams::default();
    let request = request
        .serialize_request(&KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap())
        .unwrap();
    let request = request.pem().unwrap();
    let longest = format!("{}a", "a.".repeat(126));
    assert_eq!(longest.len(), 253);
    let too_long = format!("{longest}a");
    let good = [
        "a",
        "worker-1",
        "worker-1.example.com",
        "192.0.2.7",
        &longest,
    ];
    let bad = [
        "",
        " ",
        "Worker-1",
        "worker_1",
        "worker 1",
        " worker-1",
        "worker-1\n",
        "-worker",
        "worker-",
        ".worker",
        "worker.",
        "a..b",
        "a/b",
        "../a",
        "a%2fb",
        "a:b",
        "a,O=b",
        "a\u{0}",
        "wörker",
        &too_long,
    ];
    for (names, expected) in [(&good[..], 200), (&bad[..], 400)] {
        for name in names {
            assert_eq!(is_node_name(name), expected == 200, "{name:?}");
            let body = json!({
                "token": cluster.runtime.bootstrap_tokens[0], "node_name": name,
                "csr_pem": request, "usage": "kubelet-client",
            });
            for path in [
                "/api/v1/bootstrap/join",
                "/api/v1/certificatesigningrequests",
            ] {
                let answer = send(&nobody, Method::POST, &cluster.api(path), &body).await;
                assert_eq!(code(answer), expected, "{path} {name:?}");
            }
        }
    }
    let store = &cluster.runtime.apiserver_store;
    assert_eq!(store.count("Node"), good.len());
}

/// The token would go to somebody else with the first request.
#[tokio::test]
async fn a_name_that_is_none_is_noticed_before_anything_is_sent() {
    let cluster = Running::new().await;
    let folder = TempDir::new().unwrap();
    let error = joined(&cluster, folder.path(), "Worker_1")
        .await
        .unwrap_err();
    assert!(error.to_string().contains("Worker_1"), "{error:#}");
    assert_eq!(cluster.runtime.apiserver_store.count("Node"), 0);
}

/// A certificate names the host its node has advertised. The other addresses of
/// this computer are not among them, and only Linux has one that can stand for
/// another host.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_new_node_talks_only_to_the_host_it_was_told() {
    let folder = TempDir::new().unwrap();
    super::new_cluster(folder.path());
    let file = folder.path().join("cluster.json");
    let mut manifest: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    manifest["advertise_address"] = "127.0.0.2:0".into();
    fs::write(&file, manifest.to_string()).unwrap();
    let cluster = Running::on(folder).await;
    assert!(cluster.api("").contains("127.0.0.2"));

    let worker = TempDir::new().unwrap();
    let error = joined(&cluster, worker.path(), "worker-1")
        .await
        .unwrap_err();
    let error = format!("{error:#}");
    assert!(error.contains("not valid for name"), "{error}");
    assert_eq!(cluster.runtime.apiserver_store.count("Node"), 0);
}
