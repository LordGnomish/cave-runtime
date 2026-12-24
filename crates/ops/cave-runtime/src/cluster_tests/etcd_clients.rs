// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! A client of etcd at the port of etcd.

use super::{Running, new_cluster, who::tls};
use crate::cluster_tls::{Authority as Known, Doorkeeper, WithoutCertificate, server};
use axum_server::accept::Accept;
use etcd_client::{
    Client, Compare, CompareOp, Error, EventType, PutOptions, Txn, TxnOp, WatchOptions,
};
use hyper_util::rt::TokioIo;
use std::sync::Arc;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::{Duration, timeout};
use tokio_rustls::TlsConnector;
use tonic::transport::Endpoint;
use tower::ServiceExt;
use tower::util::BoxCloneSyncService;

/// etcd's client speaks HTTP/2, and asks for it during the handshake.
pub async fn client(cluster: &Running, identity: &str) -> Client {
    let ca = std::fs::read(cluster.folder.path().join("pki/ca.crt")).unwrap();
    let mut config = rustls::ClientConfig::clone(&tls(&ca, Some(identity)));
    config.alpn_protocols = vec![b"h2".to_vec()];
    let (config, address) = (Arc::new(config), cluster.ports.etcd);
    let connect = tower::service_fn(move |_| {
        let connector = TlsConnector::from(config.clone());
        async move {
            let stream = TcpStream::connect(address).await?;
            // As every connection of a client in Go.
            stream.set_nodelay(true)?;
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

/// An answer in several packets does not wait until the client has said that it
/// has the first one, which takes a client 40 ms.
#[tokio::test]
async fn an_answer_does_not_wait_for_the_client() {
    let folder = TempDir::new().unwrap();
    new_cluster(folder.path());
    let known = Known::read(folder.path()).unwrap();
    let nobody = WithoutCertificate::Nobody;
    let tls = server(folder.path(), "apiserver", &known, nobody).unwrap();
    let door = Doorkeeper::new(tls, Duration::from_secs(1));

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let _client = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (accepted, _) = listener.accept().unwrap();
    // The same connection, to be asked about it later.
    let connection = accepted.try_clone().unwrap();
    assert!(!connection.nodelay().unwrap());
    accepted.set_nonblocking(true).unwrap();
    let _handshake = door.accept(TcpStream::from_std(accepted).unwrap(), ());
    assert!(connection.nodelay().unwrap());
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

type Stream = tokio_rustls::client::TlsStream<TcpStream>;

/// The kind of the next frame of HTTP/2, and what is in it.
async fn frame(stream: &mut Stream) -> std::io::Result<(u8, Vec<u8>)> {
    let mut head = [0; 9];
    stream.read_exact(&mut head).await?;
    let mut content = vec![0; usize::from(head[1]) << 8 | usize::from(head[2])];
    stream.read_exact(&mut content).await?;
    Ok((head[3], content))
}

/// A connection of HTTP/2 on which nothing is asked for.
async fn connection(cluster: &Running, address: std::net::SocketAddr) -> Stream {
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
    stream
}

/// How many streams a port allows on one connection of HTTP/2.
async fn streams_of(cluster: &Running, address: std::net::SocketAddr) -> u32 {
    let mut stream = connection(cluster, address).await;
    // The first frame of a server is its settings, of six bytes each.
    let (kind, settings) = frame(&mut stream).await.unwrap();
    assert_eq!(kind, 4, "{settings:?}");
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

/// A computer that has lost its power does not say goodbye.
#[tokio::test]
async fn a_client_that_does_not_answer_any_more_is_let_go() {
    let cluster = Running::new().await;
    let ports = [cluster.ports.etcd, cluster.ports.apiserver];
    let [etcd, apiserver] = ports.map(|port| asks_who_is_there(&cluster, port));
    tokio::join!(etcd, apiserver);
}

async fn asks_who_is_there(cluster: &Running, port: std::net::SocketAddr) {
    const PING: u8 = 6;
    let mut silent = connection(cluster, port).await;
    let mut answers = connection(cluster, port).await;
    let end_of_the_silent = async { while frame(&mut silent).await.is_ok() {} };
    let pings = async {
        let mut pings = 0;
        loop {
            let (kind, content) = frame(&mut answers).await.unwrap();
            if kind == PING {
                // The same with the flag that says that it is the answer.
                let answer = [&[0, 0, 8, PING, 1, 0, 0, 0, 0][..], &content].concat();
                answers.write_all(&answer).await.unwrap();
                pings += 1;
            }
            if pings == 10 {
                return;
            }
        }
    };
    let both = async { tokio::join!(end_of_the_silent, pings) };
    timeout(Duration::from_secs(40), both).await.unwrap();
}
