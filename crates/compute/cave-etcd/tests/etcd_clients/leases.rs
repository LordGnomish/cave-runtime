// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! `Lease`.

use super::*;

async fn grant(server: &Server, ttl: i64) -> i64 {
    let granted = ok(server
        .lease()
        .lease_grant(pb::LeaseGrantRequest { ttl, id: 0 })
        .await);
    assert!(granted.id > 0);
    granted.id
}

fn attached(key: impl AsRef<[u8]>, lease: i64) -> pb::PutRequest {
    pb::PutRequest {
        lease,
        ..put(key, "1")
    }
}

#[tokio::test]
async fn the_keys_of_a_lease_go_with_it() {
    let server = Server::new();
    let id = grant(&server, 60).await;
    for key in [b"a".as_slice(), b"\xff\xfe", b"moved"] {
        ok(server.kv().put(attached(key, id)).await);
    }
    server.put("moved", "2").await;
    server.put("other", "1").await;
    let ask = pb::LeaseTimeToLiveRequest { id, keys: true };
    let lease = ok(server.lease().lease_time_to_live(ask).await);
    assert_eq!(lease.keys, [b"a".as_slice(), b"\xff\xfe"]);
    assert_eq!(lease.granted_ttl, 60);
    assert!((59..=60).contains(&lease.ttl));

    let revoked = ok(server
        .lease()
        .lease_revoke(pb::LeaseRevokeRequest { id })
        .await);
    // One revision for all of them.
    assert_eq!(revision(&revoked.header), 7);
    assert_eq!(
        texts(&server.range(all()).await.kvs),
        ["moved=2", "other=1"]
    );

    let again = server
        .lease()
        .lease_revoke(pb::LeaseRevokeRequest { id })
        .await;
    let gone = "etcdserver: requested lease not found";
    refused(again, Code::NotFound, gone);
    refused(
        server.kv().put(attached("a", id)).await,
        Code::NotFound,
        gone,
    );
    let lease = ok(server.lease().lease_time_to_live(ask).await);
    assert_eq!((lease.id, lease.ttl, lease.granted_ttl), (id, -1, 0));
}

#[tokio::test]
async fn a_lease_is_renewed_as_often_as_the_client_says() {
    let server = Server::new();
    let id = grant(&server, 60).await;
    let requests = [id, 4, id].map(|id| pb::LeaseKeepAliveRequest { id });
    let requests = tokio_stream::iter(requests);
    let mut answers = ok(server.lease().lease_keep_alive(requests).await);
    // One that is not there has no time left.
    for expected in [(id, 60), (4, 0), (id, 60)] {
        let answer = answers.message().await.unwrap().unwrap();
        assert_eq!((answer.id, answer.ttl), expected);
        assert_eq!(revision(&answer.header), 1);
    }
    assert_eq!(answers.message().await.unwrap(), None);
}

#[tokio::test]
async fn a_lease_has_the_number_and_the_time_it_can_have() {
    let server = Server::new();
    let ask = |ttl, id| {
        let mut lease = server.lease();
        async move { lease.lease_grant(pb::LeaseGrantRequest { ttl, id }).await }
    };
    assert_eq!(ok(ask(60, 7).await).id, 7);
    // etcd makes it as long as its elections take.
    assert_eq!(ok(ask(1, 8).await).ttl, 2);
    let taken = "etcdserver: lease already exists";
    refused(ask(60, 7).await, Code::FailedPrecondition, taken);
    let long = "etcdserver: too large lease TTL";
    refused(ask(9_000_000_001, 9).await, Code::OutOfRange, long);
    let leases = ok(server.lease().lease_leases(pb::LeaseLeasesRequest {}).await);
    let leases: Vec<_> = leases.leases.iter().map(|lease| lease.id).collect();
    assert_eq!(leases, [7, 8]);
}

/// A client that comes back to a server that was started anew, and has lost its
/// leases, does not find its number at another client's lease.
#[tokio::test]
async fn the_numbers_of_leases_do_not_begin_anew() {
    let (before, after) = (Server::new(), Server::new());
    assert_ne!(grant(&before, 60).await, grant(&after, 60).await);
}

/// JSON has it as a number, which many programs keep as a floating-point one.
#[tokio::test]
async fn the_number_of_a_lease_is_the_same_in_every_program() {
    let server = Server::new();
    for _ in 0..50 {
        let id = grant(&server, 60).await;
        assert_eq!(id as f64 as i64, id);
        assert!(id < 1 << 53);
    }
}
