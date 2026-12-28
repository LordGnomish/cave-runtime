// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Who is there: the certificate of a connection, and nothing else.

use super::{Authority, CLUSTER, Running, answer, client, code, get, message, new_cluster, send};
use crate::cluster_runtime::ClusterRuntime;
use crate::cluster_tls::{Authority as Known, Doorkeeper, WithoutCertificate, server};
use axum::Router;
use axum::routing::get as route;
use rcgen::{ExtendedKeyUsagePurpose, IsCa};
use reqwest::Method;
use rustls::ClientConnection;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject as _};
use serde_json::{Value, json};
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use time::OffsetDateTime;
use x509_parser::pem::parse_x509_pem;

/// The administrator from the kubeconfig, on both ports.
#[tokio::test]
async fn the_administrator_is_known_by_the_certificate_in_the_kubeconfig() {
    let cluster = Running::new().await;
    let admin = cluster.administrator();
    let (status, nodes) = get(&admin, &cluster.api("/api/v1/nodes")).await.unwrap();
    assert_eq!((status, &nodes["kind"]), (200, &json!("NodeList")));
    for path in ["/healthz", "/api/etcd/health"] {
        assert_eq!(code(get(&admin, &cluster.etcd(path)).await), 200, "{path}");
    }
    let put = json!({"key": "L2E=", "value": "MQ=="});
    let url = cluster.etcd("/api/etcd/v3/kv/put");
    assert_eq!(code(send(&admin, Method::POST, &url, &put).await), 200);
}

/// A folder as the program left it before the ports asked for a certificate: no
/// certificate for the other nodes, a file with roles that is no valid YAML,
/// and everything open to others. Nobody makes a new cluster out of it.
#[tokio::test]
async fn a_cluster_from_before_goes_on_with_its_kubeconfig() {
    use std::os::unix::fs::PermissionsExt;
    let folder = TempDir::new().unwrap();
    new_cluster(folder.path());
    for name in ["pki/peer.crt", "pki/peer.key"] {
        fs::remove_file(folder.path().join(name)).unwrap();
    }
    let roles = folder.path().join("manifests/rbac.yaml");
    fs::write(roles, super::defaults::RBAC_BEFORE).unwrap();
    let mut open = vec![folder.path().to_owned()];
    for name in ["pki", "kubeconfig"] {
        let below = fs::read_dir(folder.path().join(name)).unwrap();
        open.extend(below.map(|entry| entry.unwrap().path()));
    }
    for path in open {
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let kubeconfig = folder.path().join("kubeconfig/admin.kubeconfig");
    let before = fs::read(&kubeconfig).unwrap();

    let cluster = Running::on(folder).await;
    assert_eq!(fs::read(&kubeconfig).unwrap(), before);
    let admin = cluster.administrator();
    for path in ["/api", "/api/v1/nodes", "/api/v1/cluster/members"] {
        assert_eq!(code(get(&admin, &cluster.api(path)).await), 200, "{path}");
    }
    assert_eq!(code(get(&admin, &cluster.etcd("/healthz")).await), 200);
    assert_eq!(
        code(get(&cluster.client(None), &cluster.api("/api")).await),
        401
    );
}

#[tokio::test]
async fn without_a_certificate_somebody_is_nobody_at_the_apiserver() {
    let cluster = Running::new().await;
    let nobody = cluster.client(None);
    for path in [
        "/healthz",
        "/livez",
        "/readyz",
        "/version",
        "/api/v1/bootstrap/ca",
    ] {
        assert_eq!(code(get(&nobody, &cluster.api(path)).await), 200, "{path}");
        let head = nobody.head(cluster.api(path));
        assert_eq!(answer(head).await, Ok((200, Value::String("".into()))));
    }
    for path in ["/api/v1/nodes", "/api", "/nowhere", "/healthz/"] {
        let refused = get(&nobody, &cluster.api(path)).await;
        assert_eq!(refused.as_ref().unwrap().0, 401, "{path}");
        assert_eq!(message(refused), "Unauthorized", "{path}");
    }
}

/// The two that are for new nodes get as far as the token in their body.
#[tokio::test]
async fn nobody_reaches_the_two_routes_for_new_nodes() {
    let cluster = Running::new().await;
    let nobody = cluster.client(None);
    let body = json!({
        "token": cluster.runtime.bootstrap_tokens[0],
        "node_name": "Not A Name", "csr_pem": "", "usage": "",
    });
    for path in [
        "/api/v1/bootstrap/join",
        "/api/v1/certificatesigningrequests",
    ] {
        let answer = send(&nobody, Method::POST, &cluster.api(path), &body).await;
        assert_eq!(code(answer), 400, "{path}");
    }
}

/// As etcd does with `--client-cert-auth`.
#[tokio::test]
async fn without_a_certificate_there_is_no_connection_to_etcd() {
    let cluster = Running::new().await;
    for path in ["/healthz", "/api/etcd/health", "/api/etcd/v3/version"] {
        let refused = get(&cluster.client(None), &cluster.etcd(path)).await;
        assert!(refused.is_err(), "{path}: {refused:?}");
    }
}

/// What is not a certificate of this cluster for a client that is good now is
/// not taken for "no certificate" either.
#[tokio::test]
async fn a_certificate_that_does_not_count_ends_the_connection() {
    let cluster = Running::new().await;
    let authority = cluster.authority();
    let other = Authority::like(&authority);
    let name = |authority: &Authority| {
        let (_, read) = parse_x509_pem(authority.certificate.as_bytes()).unwrap();
        let read = read.parse_x509().unwrap();
        read.subject().as_raw().to_vec()
    };
    assert_eq!(name(&other), name(&authority));
    let now = OffsetDateTime::now_utc();
    let day = time::Duration::days(1);
    let masters = &["system:masters"][..];
    let good = authority.certificate("somebody", masters, |_| {});
    let does_not_count = [
        (
            "of another authority with the same name",
            other.certificate("somebody", masters, |_| {}),
        ),
        (
            "ended",
            authority.certificate("somebody", masters, |c| {
                (c.not_before, c.not_after) = (now - day * 2, now - time::Duration::minutes(1));
            }),
        ),
        (
            "not good yet",
            authority.certificate("somebody", masters, |c| {
                (c.not_before, c.not_after) = (now + time::Duration::hours(1), now + day);
            }),
        ),
        (
            "for a server",
            authority.certificate("somebody", masters, |c| {
                c.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
            }),
        ),
        ("of an authority below this one that is none", {
            let leaf = authority.certificate("between", &[], |c| c.is_ca = IsCa::NoCa);
            let (certificate, key) = leaf.split_at(leaf.find("-----BEGIN PRIVATE").unwrap());
            let between = Authority {
                certificate: certificate.to_owned(),
                key: rcgen::KeyPair::from_pem(key).unwrap(),
            };
            let below = between.certificate("somebody", masters, |_| {});
            let (own, key) = below.split_at(below.find("-----BEGIN PRIVATE").unwrap());
            format!("{own}{certificate}{key}")
        }),
        (
            "the one of the apiserver",
            cluster.certificate_of("apiserver"),
        ),
        ("the one of etcd", cluster.certificate_of("etcd")),
        ("the authority itself", cluster.certificate_of("ca")),
    ];
    for url in [cluster.api("/healthz"), cluster.etcd("/healthz")] {
        let counts = get(&cluster.client(Some(&good)), &url).await;
        assert_eq!(code(counts), 200, "{url}");
        for (what, identity) in &does_not_count {
            let refused = get(&cluster.client(Some(identity)), &url).await;
            assert!(refused.is_err(), "{url}, {what}: {refused:?}");
        }
    }
}

/// The common name is the user and the organization the group. Without a name
/// a certificate is nobody's.
#[tokio::test]
async fn a_certificate_says_who_somebody_is() {
    let cluster = Running::new().await;
    let authority = cluster.authority();
    let nodes = cluster.api("/api/v1/nodes");
    for (user, groups, expected) in [
        ("alice", &["system:masters"][..], 200),
        ("alice", &["developers", "system:masters"], 200),
        ("alice", &["developers"], 403),
        ("alice", &[], 403),
        ("system:masters", &[], 403),
        ("system:admin", &[], 200),
        ("", &["system:masters"], 401),
    ] {
        let identity = authority.certificate(user, groups, |_| {});
        let answer = get(&cluster.client(Some(&identity)), &nodes).await;
        assert_eq!(answer.as_ref().unwrap().0, expected, "{user:?} {groups:?}");
        if expected == 403 {
            let message = message(answer);
            assert!(message.contains(&format!("User {user:?}")), "{message}");
        }
    }
    // Two names do not say which one is meant.
    let two = authority.certificate("alice", &["system:masters"], |c| {
        let name = rcgen::DnType::CustomDnType(vec![2, 5, 4, 3]);
        c.distinguished_name.push(name, "system:admin");
    });
    let answer = get(&cluster.client(Some(&two)), &nodes).await;
    assert_eq!(code(answer), 401);
}

/// Whatever a client writes into a request, it is who its certificate says.
#[tokio::test]
async fn a_header_says_nothing_about_who_somebody_is() {
    let cluster = Running::new().await;
    let alice = cluster.authority().certificate("alice", &[], |_| {});
    let nodes = cluster.api("/api/v1/nodes");
    for (client, expected) in [
        (cluster.client(None), 401),
        (cluster.client(Some(&alice)), 403),
    ] {
        let request = client
            .get(&nodes)
            .header("X-Remote-User", "system:admin")
            .header("X-Remote-Group", "system:masters")
            .header("X-Client-Cert", "CN=system:admin")
            .header("X-Forwarded-Client-Cert", "Subject=\"CN=system:admin\"")
            .header("X-Forwarded-User", "system:admin")
            .header("Authorization", "Bearer system:admin");
        let answer = answer(request).await;
        assert_eq!(answer.as_ref().unwrap().0, expected);
        let message = message(answer);
        assert!(!message.contains("system:"), "{message}");
    }
}

/// Without the authority nobody could be checked, so there is no port.
#[tokio::test]
async fn without_the_authority_no_port_opens_and_the_file_is_named() {
    for text in [None, Some(""), Some("not a certificate")] {
        let folder = TempDir::new().unwrap();
        new_cluster(folder.path());
        let file = folder.path().join("pki/ca.crt");
        match text {
            Some(text) => fs::write(&file, text).unwrap(),
            None => fs::remove_file(&file).unwrap(),
        }
        let Err(error) = ClusterRuntime::load(Some(folder.path())).await else {
            panic!("it starts with {text:?}")
        };
        let error = format!("{error:#}");
        assert!(error.contains(file.to_str().unwrap()), "{error}");
    }
}

#[tokio::test]
async fn without_the_certificate_of_a_port_none_opens_and_the_file_is_named() {
    for name in ["apiserver.crt", "etcd.key"] {
        let folder = TempDir::new().unwrap();
        new_cluster(folder.path());
        let file = folder.path().join("pki").join(name);
        fs::remove_file(&file).unwrap();
        let runtime = ClusterRuntime::load(Some(folder.path())).await.unwrap();
        let error = runtime.unwrap().open_ports().await.unwrap_err();
        let error = format!("{error:#}");
        assert!(error.contains(file.to_str().unwrap()), "{error}");
    }
}

/// A port that another program has is not passed over in silence either.
#[tokio::test]
async fn a_port_that_is_taken_is_an_error() {
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = taken.local_addr().unwrap().to_string();
    let folder = TempDir::new().unwrap();
    crate::cluster::init(folder.path(), CLUSTER, &address, "single", "", 1, false).unwrap();
    let runtime = ClusterRuntime::load(Some(folder.path())).await.unwrap();
    let error = runtime.unwrap().open_ports().await.unwrap_err();
    // The one of etcd is tried first, and another test can have that.
    let expected = "cannot listen on 127.0.0.1:";
    assert!(format!("{error:#}").contains(expected), "{error:#}");
}

/// After a restart the nodes and their parts come back at once. This test has
/// the only thread, so nobody takes their connections meanwhile.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn many_who_come_at_once_wait_at_both_ports() {
    let most = fs::read_to_string("/proc/sys/net/core/somaxconn").unwrap();
    // The system has room for so many, and for 128 when a server does not ask.
    let many = most.trim().parse::<usize>().unwrap().min(300);
    let cluster = Running::new().await;
    for port in [cluster.ports.etcd, cluster.ports.apiserver] {
        let come = |waiting| {
            let client = TcpStream::connect_timeout(&port, Duration::from_secs(5));
            client.unwrap_or_else(|e| panic!("{port} has room for {waiting}: {e}"))
        };
        let clients: Vec<_> = (0..many).map(come).collect();
        assert_eq!(clients.len(), many);
    }
}

/// What somebody can send and how long they can take before they have said who
/// they are.
#[tokio::test]
async fn nobody_has_little_room() {
    let cluster = Running::new().await;
    let nobody = cluster.client(None);
    for path in [
        "/api/v1/bootstrap/join",
        "/api/v1/certificatesigningrequests",
    ] {
        for (size, expected) in [(17 * 1024, 413), (1024, 401)] {
            let body = json!({
                "token": "x".repeat(size), "node_name": "n", "csr_pem": "", "usage": "",
            });
            let answer = send(&nobody, Method::POST, &cluster.api(path), &body).await;
            assert_eq!(code(answer), expected, "{path} {size}");
        }
    }
    let with_a_body = nobody.get(cluster.api("/healthz")).body("x");
    assert_eq!(code(answer(with_a_body).await), 413);
    // Somebody who is known sends an object of any size that the route takes.
    let admin = cluster.administrator();
    let mut role = json!({
        "apiVersion": "rbac.authorization.k8s.io/v1", "metadata": { "name": "large" },
        "rules": [{ "apiGroups": [""], "resources": ["pods"], "verbs": ["get"] }],
    });
    // Annotations have a limit of their own.
    role["rules"][0]["resourceNames"] = json!(["x".repeat(1024 * 1024)]);
    let roles = cluster.api("/apis/rbac.authorization.k8s.io/v1/clusterroles");
    let created = send(&admin, Method::POST, &roles, &role).await;
    assert_eq!(code(created), 201);
}

#[tokio::test]
async fn a_connection_of_nobody_ends_by_itself() {
    let folder = TempDir::new().unwrap();
    new_cluster(folder.path());
    let known = Known::read(folder.path()).unwrap();
    let tls = server(
        folder.path(),
        "apiserver",
        &known,
        WithoutCertificate::Nobody,
    )
    .unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let time = Duration::from_millis(300);
    let server = axum_server::from_tcp(listener)
        .unwrap()
        .acceptor(Doorkeeper::new(tls, time));
    let routes = Router::new().route("/", route(|| async { "ok" }));
    tokio::spawn(server.serve(routes.into_make_service()));

    let alice = Authority::of(folder.path()).certificate("alice", &[], |_| {});
    let ca = fs::read(folder.path().join("pki/ca.crt")).unwrap();
    for (identity, ends) in [(None, true), (Some(alice), false)] {
        // Whoever has something to say is served.
        let client = client(&ca, identity.as_deref());
        let answer = get(&client, &format!("https://{address}/")).await;
        assert_eq!(code(answer), 200);
        // A connection of its own, on which nothing is said.
        let ca = ca.clone();
        let silent = move || ends_within(time * 4, &ca, address, identity.as_deref());
        assert_eq!(tokio::task::spawn_blocking(silent).await.unwrap(), ends);
    }
}

/// Every connection shows its certificate: a session that is taken up again
/// would not, and could be one whose certificate has ended since.
#[tokio::test]
async fn no_session_is_taken_up_again() {
    let cluster = Running::new().await;
    let ca = fs::read(cluster.folder.path().join("pki/ca.crt")).unwrap();
    let identity = cluster.certificate_of("admin");
    for address in [cluster.ports.apiserver, cluster.ports.etcd] {
        let (ca, identity) = (ca.clone(), identity.clone());
        let kinds = tokio::task::spawn_blocking(move || {
            // The client keeps what it could take up again in this.
            let config = tls(&ca, Some(&identity));
            [0, 1].map(|_| {
                let (mut tls, mut stream) = connected(&config, address);
                let request = b"GET /healthz HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n";
                let mut both = rustls::Stream::new(&mut tls, &mut stream);
                both.write_all(request).unwrap();
                let mut answer = Vec::new();
                let _ = both.read_to_end(&mut answer);
                assert!(answer.starts_with(b"HTTP/1.1 200"), "{answer:?}");
                tls.handshake_kind()
            })
        });
        let full = Some(rustls::HandshakeKind::Full);
        assert_eq!(kinds.await.unwrap(), [full, full]);
    }
}

/// A client with the cryptography of this program.
pub(super) fn tls(ca: &[u8], identity: Option<&str>) -> Arc<rustls::ClientConfig> {
    let provider = crate::cluster_tls::provider();
    tls_with(provider, rustls::DEFAULT_VERSIONS, ca, identity)
}

pub(super) fn tls_with(
    provider: Arc<rustls::crypto::CryptoProvider>,
    versions: &[&'static rustls::SupportedProtocolVersion],
    ca: &[u8],
    identity: Option<&str>,
) -> Arc<rustls::ClientConfig> {
    let mut roots = rustls::RootCertStore::empty();
    for certificate in CertificateDer::pem_slice_iter(ca) {
        roots.add(certificate.unwrap()).unwrap();
    }
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(versions)
        .unwrap()
        .with_root_certificates(roots);
    Arc::new(match identity {
        None => config.with_no_client_auth(),
        Some(pem) => {
            let chain: Result<Vec<_>, _> = CertificateDer::pem_slice_iter(pem.as_bytes()).collect();
            let key = PrivateKeyDer::from_pem_slice(pem.as_bytes()).unwrap();
            config.with_client_auth_cert(chain.unwrap(), key).unwrap()
        }
    })
}

/// A connection to one of the ports after its handshake.
pub(super) fn connected(
    config: &Arc<rustls::ClientConfig>,
    address: SocketAddr,
) -> (ClientConnection, TcpStream) {
    let name = "127.0.0.1".try_into().unwrap();
    let mut tls = ClientConnection::new(config.clone(), name).unwrap();
    let mut stream = TcpStream::connect(address).unwrap();
    while tls.is_handshaking() {
        tls.complete_io(&mut stream).unwrap();
    }
    (tls, stream)
}

/// Whether the other side ends a connection within `time` on which nothing is
/// said after the handshake.
fn ends_within(time: Duration, ca: &[u8], address: SocketAddr, identity: Option<&str>) -> bool {
    let (mut tls, mut stream) = connected(&tls(ca, identity), address);
    stream.set_read_timeout(Some(time)).unwrap();
    let mut buffer = [0];
    match rustls::Stream::new(&mut tls, &mut stream).read(&mut buffer) {
        Ok(read) => read == 0,
        Err(e) => !matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut),
    }
}
