// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! A client of etcd at the port of etcd.

use super::Running;
use etcd_client::{
    Certificate, Client, Compare, CompareOp, ConnectOptions, Error, Identity, PutOptions,
    TlsOptions, Txn, TxnOp, WatchOptions,
};

/// etcd's client speaks HTTP/2, and asks for it during the handshake.
async fn client(cluster: &Running, identity: &str) -> Result<Client, Error> {
    let ca = std::fs::read(cluster.folder.path().join("pki/ca.crt")).unwrap();
    // The first part of it is the certificate.
    let key = identity.find("-----BEGIN PRIVATE KEY").unwrap();
    let (certificate, key) = identity.split_at(key);
    let tls = TlsOptions::new()
        .ca_certificate(Certificate::from_pem(ca))
        .identity(Identity::from_pem(certificate, key));
    let options = ConnectOptions::new().with_tls(tls);
    Client::connect([cluster.etcd("")], Some(options)).await
}

#[tokio::test]
async fn a_client_of_etcd_is_at_home_at_the_port_of_etcd() {
    let cluster = Running::new().await;
    let mut etcd = client(&cluster, &cluster.certificate_of("admin"))
        .await
        .unwrap();

    let members = etcd.member_list().await.unwrap();
    let member = &members.members()[0];
    assert_eq!((member.id(), member.name()), (1, "node-1"));
    // A client that goes on with the addresses in it finds the same port.
    assert_eq!(member.client_urls(), [cluster.etcd("")]);
    assert_eq!(etcd.status().await.unwrap().leader(), 1);

    let all = WatchOptions::new().with_prefix();
    let mut watch = etcd.watch("/registry/", Some(all)).await.unwrap();
    assert!(watch.message().await.unwrap().unwrap().created());
    let value = b"k8s\0\xff\xfe";
    let create = Txn::new()
        .when([Compare::mod_revision("/registry/a", CompareOp::Equal, 0)])
        .and_then([TxnOp::put("/registry/a", value, Some(PutOptions::new()))]);
    let created = etcd.txn(create).await.unwrap();
    assert!(created.succeeded());
    let found = etcd.get("/registry/a", None).await.unwrap();
    assert_eq!(found.kvs()[0].value(), value);
    let change = watch.message().await.unwrap().unwrap();
    let kv = change.events()[0].kv().unwrap();
    let revision = created.header().unwrap().revision();
    assert_eq!((kv.value(), kv.mod_revision()), (&value[..], revision));
}

/// What stands in front of the port stands in front of this too.
#[tokio::test]
async fn a_client_of_etcd_without_the_right_is_refused() {
    let cluster = Running::new().await;
    let somebody = cluster
        .authority()
        .certificate("alice", &["developers"], |_| {});
    let mut etcd = client(&cluster, &somebody).await.unwrap();
    let refusal = etcd.get("/registry/a", None).await.unwrap_err();
    let Error::GRpcStatus(status) = refusal else {
        panic!("{refusal}");
    };
    assert_eq!(status.code() as i32, 7, "{status}");
}
