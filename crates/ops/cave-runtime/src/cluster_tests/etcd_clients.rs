// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! A client of etcd at the port of etcd.

use super::{Running, who::tls};
use etcd_client::{Client, Compare, CompareOp, Error, PutOptions, Txn, TxnOp, WatchOptions};
use hyper_util::rt::TokioIo;
use std::sync::Arc;
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tonic::transport::Endpoint;
use tower::ServiceExt;
use tower::util::BoxCloneSyncService;

/// etcd's client speaks HTTP/2, and asks for it during the handshake.
async fn client(cluster: &Running, identity: &str) -> Client {
    let ca = std::fs::read(cluster.folder.path().join("pki/ca.crt")).unwrap();
    let mut config = rustls::ClientConfig::clone(&tls(&ca, Some(identity)));
    config.alpn_protocols = vec![b"h2".to_vec()];
    let (config, address) = (Arc::new(config), cluster.ports.etcd);
    let connect = tower::service_fn(move |_| {
        let connector = TlsConnector::from(config.clone());
        async move {
            let stream = TcpStream::connect(address).await?;
            let stream = connector.connect(address.ip().into(), stream).await?;
            let (_, connection) = stream.get_ref();
            assert_eq!(connection.alpn_protocol(), Some(&b"h2"[..]));
            std::io::Result::Ok(TokioIo::new(stream))
        }
    });
    // The connection has TLS already, so the channel is not told of it.
    let endpoint = Endpoint::from_shared(format!("http://{address}")).unwrap();
    let channel = endpoint.connect_with_connector(connect).await.unwrap();
    let channel = BoxCloneSyncService::new(channel.map_err(Into::into));
    let channel = etcd_client::Channel::Custom(channel);
    Client::from_channel(channel, None).await.unwrap()
}

#[tokio::test]
async fn a_client_of_etcd_is_at_home_at_the_port_of_etcd() {
    let cluster = Running::new().await;
    let mut etcd = client(&cluster, &cluster.certificate_of("admin")).await;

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
    let mut etcd = client(&cluster, &somebody).await;
    let refusal = etcd.get("/registry/a", None).await.unwrap_err();
    let Error::GRpcStatus(status) = refusal else {
        panic!("{refusal}");
    };
    assert_eq!(status.code() as i32, 7, "{status}");
}
