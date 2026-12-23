// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! A client of etcd at the port of etcd.

use super::{Running, who::tls};
use etcd_client::{
    Client, Compare, CompareOp, Error, EventType, PutOptions, Txn, TxnOp, WatchOptions,
};
use hyper_util::rt::TokioIo;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::{Duration, timeout};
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

/// Nobody renews it, as after the end of a client that had a lock.
#[tokio::test]
async fn the_keys_of_a_lease_go_when_its_time_is_over() {
    let cluster = Running::new().await;
    let mut etcd = client(&cluster, &cluster.certificate_of("admin")).await;
    let mut watch = etcd.watch("lock", None).await.unwrap();
    assert!(watch.message().await.unwrap().unwrap().created());
    let renewed = etcd.lease_grant(2, None).await.unwrap().id();
    let ended = etcd.lease_grant(2, None).await.unwrap().id();
    for (key, lease) in [("kept", renewed), ("lock", ended)] {
        let options = PutOptions::new().with_lease(lease);
        etcd.put(key, "1", Some(options)).await.unwrap();
    }
    let put = watch.message().await.unwrap().unwrap();
    assert_eq!(put.events()[0].event_type(), EventType::Put);

    let (mut keeper, _answers) = etcd.lease_keep_alive(renewed).await.unwrap();
    let renew = async {
        loop {
            keeper.keep_alive().await.unwrap();
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    };
    let change = tokio::select! {
        change = timeout(Duration::from_secs(20), watch.message()) => change,
        () = renew => unreachable!(),
    };
    let change = change.expect("the key goes").unwrap().unwrap();
    assert_eq!(change.events()[0].event_type(), EventType::Delete);
    let left = etcd.leases().await.unwrap();
    let left: Vec<_> = left.leases().iter().map(|lease| lease.id()).collect();
    assert_eq!(left, [renewed]);
    assert_eq!(etcd.get("kept", None).await.unwrap().count(), 1);
}

/// How many streams a port allows on one connection of HTTP/2.
async fn streams_of(cluster: &Running, address: std::net::SocketAddr) -> u32 {
    let ca = std::fs::read(cluster.folder.path().join("pki/ca.crt")).unwrap();
    let config = tls(&ca, Some(&cluster.certificate_of("admin")));
    let stream = TcpStream::connect(address).await.unwrap();
    let connected = TlsConnector::from(config).connect(address.ip().into(), stream);
    let mut stream = connected.await.unwrap();
    let empty_settings = [0, 0, 0, 4, 0, 0, 0, 0, 0];
    let start = [
        b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n".as_slice(),
        &empty_settings,
    ];
    stream.write_all(&start.concat()).await.unwrap();
    // The first frame of a server is its settings, of six bytes each.
    let mut head = [0; 9];
    stream.read_exact(&mut head).await.unwrap();
    assert_eq!(head[3], 4, "{head:?}");
    let mut settings = vec![0; usize::from(head[1]) << 8 | usize::from(head[2])];
    stream.read_exact(&mut settings).await.unwrap();
    let streams = settings.chunks(6).find(|setting| setting[..2] == [0, 3]);
    let streams = streams.expect("the number of streams");
    u32::from_be_bytes(streams[2..].try_into().unwrap())
}

/// Every watch of a client of etcd can be a stream of its own.
#[tokio::test]
async fn the_number_of_streams_is_that_of_etcd_at_its_port_alone() {
    let cluster = Running::new().await;
    assert_eq!(streams_of(&cluster, cluster.ports.etcd).await, u32::MAX);
    assert_eq!(streams_of(&cluster, cluster.ports.apiserver).await, 200);
}
