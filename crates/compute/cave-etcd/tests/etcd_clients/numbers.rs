// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What the store has counted after some requests. The numbers are those that
//! etcd 3.7.5 has after the same ones from `etcdctl`.

use super::watches::Stream;
use super::{changed_in, one, op, pb, put, Op, Server};
use prometheus_client::encoding::prometheus_text;
use prometheus_client::registry::Registry;

fn numbers(server: &Server) -> String {
    let mut registry = Registry::default();
    cave_etcd::metrics::register(&server.store, &mut registry);
    let mut text = String::new();
    prometheus_text::encode(&mut text, &registry).unwrap();
    text
}

fn value(numbers: &str, series: &str) -> Option<f64> {
    let line = numbers.lines().find_map(|line| line.strip_prefix(series))?;
    line.strip_prefix(' ')?.parse().ok()
}

fn watch(key: &str) -> pb::WatchCreateRequest {
    pb::WatchCreateRequest {
        key: key.into(),
        ..Default::default()
    }
}

fn handled(method: &str, service: &str, kind: &str, code: &str) -> String {
    format!(
        r#"grpc_server_handled_total{{grpc_type="{kind}",grpc_service="etcdserverpb.{service}",grpc_method="{method}",grpc_code="{code}"}}"#
    )
}

#[tokio::test]
async fn the_same_requests_give_the_same_numbers_as_in_etcd() {
    let server = Server::new();
    let before = numbers(&server);
    let compacted = "etcd_debugging_mvcc_compact_revision";
    assert_eq!(value(&before, compacted), Some(-1.0));
    assert_eq!(value(&before, "etcd_mvcc_put_total"), Some(0.0));

    server.put("a", "1").await;
    server.put("b", "2").await;
    server.get("a").await;
    server.range(super::all()).await;
    server.delete("a", "").await;
    let txn = pb::TxnRequest {
        compare: vec![changed_in("b", 3)],
        success: vec![
            op(Op::RequestPut(put("c", "3"))),
            op(Op::RequestPut(put("d", "4"))),
        ],
        failure: vec![op(Op::RequestRange(one("b")))],
    };
    assert!(super::ok(server.kv().txn(txn).await).succeeded);
    let late = pb::RangeRequest {
        revision: 99,
        ..one("nothing")
    };
    server.kv().range(late).await.unwrap_err();
    // Two comparisons, of which the first does not hold, and two ranges.
    let txn = pb::TxnRequest {
        compare: vec![changed_in("b", 9), changed_in("b", 3)],
        success: vec![op(Op::RequestPut(put("c", "3")))],
        failure: vec![
            op(Op::RequestRange(one("b"))),
            op(Op::RequestRange(one("c"))),
        ],
    };
    assert!(!super::ok(server.kv().txn(txn).await).succeeded);

    let mut watching = Stream::open(&server, "").await;
    watching.create(watch("b")).await;
    server.put("b", "5").await;
    assert_eq!(watching.next().await.events.len(), 1);
    // The stream goes on when the client has taken the answer.
    while value(&numbers(&server), "cave_etcd_watch_lag_revisions") != Some(0.0) {
        tokio::task::yield_now().await;
    }

    let after = numbers(&server);
    for (series, expected) in [
        ("etcd_mvcc_put_total", 5.0),
        ("etcd_mvcc_delete_total", 1.0),
        ("etcd_mvcc_range_total", 7.0),
        ("etcd_mvcc_txn_total", 2.0),
        ("etcd_debugging_mvcc_total_put_size_in_bytes", 10.0),
        ("etcd_debugging_mvcc_keys_total", 3.0),
        ("etcd_debugging_mvcc_current_revision", 6.0),
        ("etcd_debugging_mvcc_events_total", 1.0),
        ("etcd_debugging_mvcc_watch_stream_total", 1.0),
        ("etcd_debugging_mvcc_watcher_total", 1.0),
        (r#"etcd_server_id{server_id="1"}"#, 1.0),
        (&handled("Put", "KV", "unary", "OK"), 3.0),
        (&handled("Range", "KV", "unary", "OK"), 2.0),
        (&handled("Range", "KV", "unary", "OutOfRange"), 1.0),
        (&handled("Txn", "KV", "unary", "OK"), 2.0),
        (&handled("DeleteRange", "KV", "unary", "OK"), 1.0),
    ] {
        assert_eq!(value(&after, series), Some(expected), "{series}");
    }
    let started = r#"grpc_server_started_total{grpc_type="bidi_stream",grpc_service="etcdserverpb.Watch",grpc_method="Watch"}"#;
    assert_eq!(value(&after, started), Some(1.0));
    let over = handled("Watch", "Watch", "bidi_stream", "Canceled");
    assert_eq!(value(&after, &over), None, "it goes on");

    drop(watching);
    while value(&numbers(&server), "etcd_debugging_mvcc_watch_stream_total") != Some(0.0) {
        tokio::task::yield_now().await;
    }
    let after = numbers(&server);
    assert_eq!(
        value(&after, "etcd_debugging_mvcc_watcher_total"),
        Some(0.0)
    );
    assert_eq!(value(&after, &over), Some(1.0));

    super::ok(server.compact(4).await);
    assert_eq!(value(&numbers(&server), compacted), Some(4.0));
    // No key is in a name or a label.
    assert!(!after.contains("nothing"));
}

/// A client that does not read holds up its own stream only, and is seen.
#[tokio::test]
async fn a_watch_whose_client_does_not_read_lags() {
    let server = Server::new();
    let mut slow = Stream::open(&server, "").await;
    slow.create(watch("b")).await;
    let lag = || value(&numbers(&server), "cave_etcd_watch_lag_revisions").unwrap();
    assert_eq!(lag(), 0.0);
    // More answers than wait for a client.
    for number in 0..100 {
        server.put("b", number.to_string()).await;
        tokio::task::yield_now().await;
    }
    while lag() < 50.0 {
        tokio::task::yield_now().await;
    }
    let mut events = 0;
    while events < 100 {
        events += slow.next().await.events.len();
    }
    while lag() != 0.0 {
        tokio::task::yield_now().await;
    }
}

/// A lease whose time is over counts as revoked, too, as in etcd. What is there
/// after a restart was not granted again.
#[tokio::test]
async fn what_becomes_of_leases_is_counted() {
    let server = Server::new();
    let counted = |server: &Server| {
        let numbers = numbers(server);
        [
            "etcd_debugging_lease_granted_total",
            "etcd_debugging_lease_renewed_total",
            "etcd_debugging_lease_revoked_total",
            "etcd_debugging_server_lease_expired_total",
        ]
        .map(|name| value(&numbers, name))
    };
    let is = |numbers: [u32; 4]| numbers.map(|number| Some(f64::from(number)));
    assert_eq!(counted(&server), is([0, 0, 0, 0]));
    for (id, ttl) in [(1, 600), (2, 1)] {
        let request = pb::LeaseGrantRequest { ttl, id };
        super::ok(server.lease().lease_grant(request).await);
    }
    let twice = pb::LeaseGrantRequest { ttl: 600, id: 1 };
    server.lease().lease_grant(twice).await.unwrap_err();
    assert_eq!(counted(&server), is([2, 0, 0, 0]));

    let requests = [1, 1234].map(|id| pb::LeaseKeepAliveRequest { id });
    let requests = tokio_stream::iter(requests);
    let mut answers = super::ok(server.lease().lease_keep_alive(requests).await);
    while answers.message().await.unwrap().is_some() {}
    assert_eq!(counted(&server), is([2, 1, 0, 0]));

    let revoke = pb::LeaseRevokeRequest { id: 1 };
    super::ok(server.lease().lease_revoke(revoke).await);
    server.lease().lease_revoke(revoke).await.unwrap_err();
    assert_eq!(counted(&server), is([2, 1, 1, 0]));

    // The shortest time that there is.
    tokio::time::sleep(std::time::Duration::from_millis(2100)).await;
    server.store.expire_leases();
    server.store.expire_leases();
    assert_eq!(counted(&server), is([2, 1, 2, 1]));

    server.store.restore_lease(3, 600);
    assert_eq!(counted(&server), is([2, 1, 2, 1]));
}
