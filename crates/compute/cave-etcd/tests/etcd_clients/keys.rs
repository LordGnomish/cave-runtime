// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! `KV`.

use super::*;
use cave_etcd::pb::range_request::{SortOrder, SortTarget};
use cave_etcd::pb::response_op::Response as Done;

/// What Kubernetes stores is protobuf.
#[tokio::test]
async fn keys_and_values_are_bytes() {
    let server = Server::new();
    let (key, value) = (b"/k\xff\x00", b"k8s\x00\xff\xfe\x0a");
    server.put(key, value).await;
    server.put(b"/k\xff\x01", b"other").await;
    server.put(b"/k\xef\xbf\xbd", b"text").await;
    assert_eq!(server.get(key).await.as_deref(), Some(&value[..]));
    let range = pb::RangeRequest {
        range_end: b"/l".to_vec(),
        ..one("/k")
    };
    let found = server.range(range).await;
    let keys: Vec<_> = found.kvs.iter().map(|kv| kv.key.as_slice()).collect();
    assert_eq!(keys, [b"/k\xef\xbf\xbd", &b"/k\xff\x00"[..], b"/k\xff\x01"]);
}

#[tokio::test]
async fn a_range_can_be_limited_counted_and_sorted() {
    let server = Server::new();
    for (key, value) in [("a", "3"), ("b", "1"), ("c", "2"), ("b", "0"), ("a", "9")] {
        server.put(key, value).await;
    }
    let ask = |change: fn(&mut pb::RangeRequest)| {
        let mut req = all();
        change(&mut req);
        server.range(req)
    };

    let some = ask(|req| req.limit = 2).await;
    assert_eq!(texts(&some.kvs), ["a=9", "b=0"]);
    assert_eq!(
        (some.more, some.count, revision(&some.header)),
        (true, 3, 6)
    );
    let exactly = ask(|req| req.limit = 3).await;
    assert_eq!((exactly.kvs.len(), exactly.more), (3, false));

    let count = ask(|req| (req.count_only, req.limit) = (true, 1)).await;
    assert_eq!((count.kvs.len(), count.more, count.count), (0, false, 3));
    assert_eq!(
        texts(&ask(|req| req.keys_only = true).await.kvs),
        ["a=", "b=", "c="]
    );

    let sorted = |target: SortTarget, order: SortOrder, limit| {
        server.range(pb::RangeRequest {
            sort_target: target.into(),
            sort_order: order.into(),
            limit,
            ..all()
        })
    };
    use SortOrder::{Ascend, Descend, None as Unsaid};
    for (target, order, expected) in [
        (SortTarget::Key, Descend, ["c=2", "b=0", "a=9"]),
        (SortTarget::Value, Ascend, ["b=0", "c=2", "a=9"]),
        (SortTarget::Value, Descend, ["a=9", "c=2", "b=0"]),
        (SortTarget::Mod, Unsaid, ["c=2", "b=0", "a=9"]),
        (SortTarget::Create, Descend, ["c=2", "b=0", "a=9"]),
        (SortTarget::Version, Ascend, ["c=2", "a=9", "b=0"]),
    ] {
        let found = sorted(target, order, 0).await;
        assert_eq!(texts(&found.kvs), expected, "{target:?} {order:?}");
        // The limit counts after the order. If none is said, one key more than
        // the limit is read and only those are sorted (`rangeLimit`).
        let first = sorted(target, order, 1).await;
        let expected = if order == Unsaid {
            &["b=0"]
        } else {
            &expected[..1]
        };
        assert_eq!(texts(&first.kvs), expected, "{target:?} {order:?}");
        assert!(first.more);
    }
    // What is alike stays in the order of the keys, downwards too.
    let alike = sorted(SortTarget::Version, Descend, 0).await;
    assert_eq!(texts(&alike.kvs), ["a=9", "b=0", "c=2"]);

    // What the revisions leave out is still counted.
    let found = ask(|req| (req.min_mod_revision, req.max_create_revision) = (5, 2)).await;
    assert_eq!(
        (texts(&found.kvs), found.count),
        (vec!["a=9".to_string()], 3)
    );
    let found = ask(|req| (req.max_mod_revision, req.limit) = (5, 1)).await;
    assert_eq!(
        (texts(&found.kvs), found.more),
        (vec!["b=0".to_string()], true)
    );
    let found = ask(|req| req.min_create_revision = 4).await;
    assert_eq!(texts(&found.kvs), ["c=2"]);
}

/// `FastKeysOnly`: only a list in the order of the values looks at more than
/// the names, and has the leases too.
#[tokio::test]
async fn the_names_of_keys_come_without_their_leases() {
    let server = Server::new();
    let lease = pb::LeaseGrantRequest { ttl: 600, id: 7 };
    ok(server.lease().lease_grant(lease).await);
    let attached = pb::PutRequest {
        lease: 7,
        ..put("a", "1")
    };
    ok(server.kv().put(attached).await);
    server.put("b", "2").await;
    for (target, lease) in [
        (SortTarget::Key, 0),
        (SortTarget::Mod, 0),
        (SortTarget::Value, 7),
    ] {
        let names = pb::RangeRequest {
            keys_only: true,
            sort_target: target.into(),
            sort_order: SortOrder::Ascend.into(),
            ..all()
        };
        let in_a_transaction = pb::TxnRequest {
            success: vec![op(Op::RequestRange(names.clone()))],
            ..Default::default()
        };
        let mut done = ok(server.kv().txn(in_a_transaction).await);
        let Some(Done::ResponseRange(done)) = done.responses.remove(0).response else {
            panic!("a range is answered with a range");
        };
        for found in [server.range(names).await, done] {
            let first = &found.kvs[0];
            assert_eq!((first.value.len(), first.lease), (0, lease), "{target:?}");
            assert_eq!((first.create_revision, first.version), (2, 1));
            assert_eq!((found.kvs.len(), found.count), (2, 2));
        }
    }
    assert_eq!(server.range(all()).await.kvs[0].lease, 7);
}

/// Kubernetes reads a long list in parts, all of the revision of the first.
#[tokio::test]
async fn a_list_is_read_in_the_revision_it_began_in() {
    let server = Server::new();
    for key in ["a", "b", "c", "d"] {
        server.put(key, "old").await;
    }
    let first = server.range(pb::RangeRequest { limit: 2, ..all() }).await;
    let began = revision(&first.header);
    server.put("c", "new").await;
    server.put("cc", "new").await;
    server.delete("d", "").await;
    let rest = pb::RangeRequest {
        key: b"b\0".to_vec(),
        revision: began,
        ..all()
    };
    let rest = server.range(rest).await;
    assert_eq!(texts(&rest.kvs), ["c=old", "d=old"]);
    assert_eq!((rest.count, revision(&rest.header)), (2, began + 3));
}

#[tokio::test]
async fn a_compaction_leaves_what_there_was_in_its_revision() {
    const COMPACTED: &str = "etcdserver: mvcc: required revision has been compacted";
    const FUTURE: &str = "etcdserver: mvcc: required revision is a future revision";
    let server = Server::new();
    server.put("a", "written once").await;
    server.put("b", "1").await;
    server.put("b", "2").await;
    server.put("b", "3").await;
    ok(server.compact(4).await);
    let at = |revision| pb::RangeRequest { revision, ..all() };
    let found = server.range(at(4)).await;
    assert_eq!(texts(&found.kvs), ["a=written once", "b=2"]);
    refused(server.kv().range(at(3)).await, Code::OutOfRange, COMPACTED);
    refused(server.kv().range(at(6)).await, Code::OutOfRange, FUTURE);
    refused(server.compact(4).await, Code::OutOfRange, COMPACTED);
    refused(server.compact(6).await, Code::OutOfRange, FUTURE);
}

/// What Kubernetes does to create, to update and to delete an object.
#[tokio::test]
async fn a_transaction_answers_with_what_each_operation_did() {
    let server = Server::new();
    let create = |value: &str| pb::TxnRequest {
        compare: vec![changed_in("pod", 0)],
        success: vec![op(Op::RequestPut(put("pod", value)))],
        failure: vec![op(Op::RequestRange(one("pod")))],
    };
    let created = ok(server.kv().txn(create("1")).await);
    assert!(created.succeeded);
    assert_eq!(revision(&created.header), 2);
    let done = created.responses[0].response.as_ref();
    let Some(Done::ResponsePut(done)) = done else {
        panic!("{done:?}");
    };
    assert_eq!(done.header.unwrap().revision, 2);

    let again = ok(server.kv().txn(create("2")).await);
    assert!(!again.succeeded);
    let found = again.responses[0].response.as_ref();
    let Some(Done::ResponseRange(found)) = found else {
        panic!("{found:?}");
    };
    assert_eq!(
        (texts(&found.kvs), found.count),
        (vec!["pod=1".to_string()], 1)
    );
    assert_eq!((found.kvs[0].mod_revision, revision(&again.header)), (2, 2));

    let delete = pb::DeleteRangeRequest {
        prev_kv: true,
        key: b"pod".to_vec(),
        ..Default::default()
    };
    let delete = pb::TxnRequest {
        compare: vec![changed_in("pod", 2)],
        success: vec![op(Op::RequestDeleteRange(delete))],
        failure: Vec::new(),
    };
    let deleted = ok(server.kv().txn(delete).await);
    let done = deleted.responses[0].response.as_ref();
    let Some(Done::ResponseDeleteRange(done)) = done else {
        panic!("{done:?}");
    };
    assert_eq!(
        (done.deleted, texts(&done.prev_kvs)),
        (1, vec!["pod=1".to_string()])
    );
    assert_eq!(revision(&deleted.header), 3);
}

/// However much a request changes, it is one revision, and its operations see
/// what those before them have done.
#[tokio::test]
async fn a_request_is_one_revision() {
    let server = Server::new();
    let inner = pb::TxnRequest {
        // This is compared before anything is done.
        compare: vec![changed_in("a", 0)],
        success: vec![
            op(Op::RequestPut(put("b", "2"))),
            op(Op::RequestRange(all())),
        ],
        failure: Vec::new(),
    };
    let req = pb::TxnRequest {
        success: vec![
            op(Op::RequestPut(put("a", "1"))),
            op(Op::RequestTxn(inner)),
            op(Op::RequestPut(put("c", "3"))),
        ],
        ..Default::default()
    };
    let done = ok(server.kv().txn(req).await);
    let within = done.responses[1].response.as_ref();
    let Some(Done::ResponseTxn(within)) = within else {
        panic!("{within:?}");
    };
    assert!(within.succeeded);
    let seen = within.responses[1].response.as_ref();
    let Some(Done::ResponseRange(seen)) = seen else {
        panic!("{seen:?}");
    };
    assert_eq!(texts(&seen.kvs), ["a=1", "b=2"]);
    let found = server.range(all()).await;
    let revisions: Vec<_> = found.kvs.iter().map(|kv| kv.mod_revision).collect();
    assert_eq!((revisions, revision(&found.header)), (vec![2; 3], 2));

    let deleted = server.delete("a", "c").await;
    assert_eq!((deleted.deleted, revision(&deleted.header)), (2, 3));
    // Nothing is changed, so there is no new one.
    let deleted = server.delete("a", "c").await;
    assert_eq!((deleted.deleted, revision(&deleted.header)), (0, 3));
}

#[tokio::test]
async fn a_transaction_that_cannot_be_done_does_nothing() {
    let server = Server::new();
    let attached = pb::PutRequest {
        lease: 77,
        ..put("b", "1")
    };
    let future = pb::RangeRequest {
        revision: 9,
        ..one("a")
    };
    let kept = pb::PutRequest {
        ignore_value: true,
        ..put("nothing", "")
    };
    for (last, code, text) in [
        (
            Op::RequestPut(attached),
            Code::NotFound,
            "etcdserver: requested lease not found",
        ),
        (
            Op::RequestRange(future),
            Code::OutOfRange,
            "etcdserver: mvcc: required revision is a future revision",
        ),
        (
            Op::RequestPut(kept),
            Code::InvalidArgument,
            "etcdserver: key not found",
        ),
    ] {
        let req = pb::TxnRequest {
            success: vec![op(Op::RequestPut(put("a", "1"))), op(last)],
            ..Default::default()
        };
        refused(server.kv().txn(req).await, code, text);
        let found = server.range(all()).await;
        assert_eq!((found.count, revision(&found.header)), (0, 1));
    }
}

#[tokio::test]
async fn a_put_can_keep_the_value_or_the_lease() {
    let server = Server::new();
    let grant = pb::LeaseGrantRequest { ttl: 60, id: 5 };
    ok(server.lease().lease_grant(grant).await);
    let first = pb::PutRequest {
        lease: 5,
        ..put("a", "1")
    };
    ok(server.kv().put(first).await);
    let new_value = pb::PutRequest {
        ignore_lease: true,
        prev_kv: true,
        ..put("a", "2")
    };
    let done = ok(server.kv().put(new_value).await);
    assert_eq!(texts(done.prev_kv.as_slice()), ["a=1"]);
    let kv = &server.range(one("a")).await.kvs[0];
    assert_eq!(
        (kv.lease, kv.version, kv.value.as_slice()),
        (5, 2, &b"2"[..])
    );
    let no_lease = pb::PutRequest {
        ignore_value: true,
        ..put("a", "")
    };
    ok(server.kv().put(no_lease).await);
    let kv = &server.range(one("a")).await.kvs[0];
    assert_eq!(
        (kv.lease, kv.version, kv.value.as_slice()),
        (0, 3, &b"2"[..])
    );
    ok(server
        .lease()
        .lease_revoke(pb::LeaseRevokeRequest { id: 5 })
        .await);
    assert!(server.get("a").await.is_some());
}

/// `txn.Put` and `checkPut` look at the lease first, and then at the key.
#[tokio::test]
async fn a_lease_that_is_missing_is_said_before_a_key() {
    let server = Server::new();
    let missing = pb::PutRequest {
        ignore_value: true,
        lease: 5,
        ..put("nothing", "")
    };
    let text = "etcdserver: requested lease not found";
    let answer = server.kv().put(missing.clone()).await;
    refused(answer, Code::NotFound, text);
    let within = pb::TxnRequest {
        success: vec![op(Op::RequestPut(missing))],
        ..Default::default()
    };
    refused(server.kv().txn(within).await, Code::NotFound, text);
}

#[tokio::test]
async fn a_request_that_makes_no_sense_is_refused() {
    let server = Server::new();
    let invalid = |text: &str| (Code::InvalidArgument, format!("etcdserver: {text}"));
    let bad_ranges = [
        (one(""), "key is not provided"),
        (
            pb::RangeRequest {
                sort_order: 7,
                ..one("a")
            },
            "invalid sort option",
        ),
    ];
    for (req, text) in bad_ranges {
        let (code, text) = invalid(text);
        refused(server.kv().range(req).await, code, &text);
    }

    let value = pb::PutRequest {
        ignore_value: true,
        ..put("a", "1")
    };
    let lease = pb::PutRequest {
        ignore_lease: true,
        lease: 1,
        ..put("a", "1")
    };
    let large = put("a", vec![0; 1536 * 1024]);
    let deletes = pb::DeleteRangeRequest {
        key: b"a".to_vec(),
        range_end: b"c".to_vec(),
        ..Default::default()
    };
    let either = |then: &str, or: &str| pb::TxnRequest {
        success: vec![op(Op::RequestPut(put(then, "")))],
        failure: vec![op(Op::RequestPut(put(or, "")))],
        ..Default::default()
    };
    let duplicate = "duplicate key given in txn request";
    let cases = [
        (vec![Op::RequestPut(put("", "1"))], "key is not provided"),
        (vec![Op::RequestPut(value)], "value is provided"),
        (vec![Op::RequestPut(lease)], "lease is provided"),
        (vec![Op::RequestPut(large)], "request is too large"),
        (
            vec![Op::RequestPut(put("b", "")), Op::RequestPut(put("b", ""))],
            duplicate,
        ),
        (
            vec![
                Op::RequestPut(put("b", "")),
                Op::RequestDeleteRange(deletes.clone()),
            ],
            duplicate,
        ),
        (
            vec![
                Op::RequestTxn(either("b", "x")),
                Op::RequestDeleteRange(deletes.clone()),
            ],
            duplicate,
        ),
        (
            vec![
                Op::RequestTxn(either("x", "b")),
                Op::RequestPut(put("b", "")),
            ],
            duplicate,
        ),
        (
            vec![Op::RequestRange(one("a")); 129],
            "too many operations in txn request",
        ),
    ];
    for (ops, text) in cases {
        let (code, text) = invalid(text);
        if let [Op::RequestPut(put)] = ops.as_slice() {
            refused(server.kv().put(put.clone()).await, code, &text);
        }
        let req = pb::TxnRequest {
            success: ops.into_iter().map(op).collect(),
            ..Default::default()
        };
        refused(server.kv().txn(req).await, code, &text);
    }
    // Only one of the two branches is taken.
    let req = pb::TxnRequest {
        success: vec![op(Op::RequestTxn(either("b", "b")))],
        ..Default::default()
    };
    ok(server.kv().txn(req).await);
}

/// The end `\0` is no end for a delete, and for `checkIntervals` it is one like
/// any other, before every key: a transaction may delete the keys from one on
/// and put some of them.
#[tokio::test]
async fn the_last_keys_can_be_replaced_in_one_transaction() {
    let server = Server::new();
    for key in ["a", "b", "c"] {
        server.put(key, "old").await;
    }
    let delete = pb::DeleteRangeRequest {
        key: b"b".to_vec(),
        range_end: vec![0],
        ..Default::default()
    };
    let replace = pb::TxnRequest {
        success: vec![
            op(Op::RequestDeleteRange(delete)),
            op(Op::RequestPut(put("c", "new"))),
        ],
        ..Default::default()
    };
    let done = ok(server.kv().txn(replace).await);
    assert_eq!(revision(&done.header), 5);
    let found = server.range(all()).await;
    assert_eq!(texts(&found.kvs), ["a=old", "c=new"]);
    let new = &found.kvs[1];
    assert_eq!(
        (new.create_revision, new.mod_revision, new.version),
        (5, 5, 1)
    );
}

/// Many operations in transactions within others, of which each has few.
#[test]
fn a_transaction_with_many_operations_is_looked_at_quickly() {
    let key = |n: usize| (n as u32).to_be_bytes()[1..].to_vec();
    let many = |ops: Vec<Op>| {
        let mut ops: Vec<_> = ops.into_iter().map(op).collect();
        while ops.len() > 25 {
            let within = ops.chunks(25).map(|ops| {
                op(Op::RequestTxn(pb::TxnRequest {
                    success: ops.to_vec(),
                    ..Default::default()
                }))
            });
            ops = within.collect();
        }
        ops
    };
    let deletes = (0..50_000).map(|n| {
        Op::RequestDeleteRange(pb::DeleteRangeRequest {
            key: key(2 * n),
            ..Default::default()
        })
    });
    let puts = (0..50_000).map(|n| Op::RequestPut(put(key(2 * n + 1), "")));
    // Every key that is put is looked for among those that are deleted.
    let req = pb::TxnRequest {
        success: [many(deletes.collect()), many(puts.collect())].concat(),
        ..Default::default()
    };
    let (done, answer) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let answer = runtime.block_on(async { Server::new().kv().txn(req).await });
        let _ = done.send(answer);
    });
    let answer = answer.recv_timeout(std::time::Duration::from_secs(20));
    let answer = ok(answer.expect("it does not take long"));
    assert_eq!(revision(&answer.header), 2);
}

/// What a transaction may answer with has an end. It is far behind everything
/// there is, once.
#[tokio::test]
async fn a_transaction_has_a_largest_answer() {
    let server = Server::new();
    server.put("large", vec![b'x'; 1024 * 1024]).await;
    let read = |many: usize| pb::TxnRequest {
        success: vec![op(Op::RequestRange(one("large"))); many],
        ..Default::default()
    };
    let done = ok(server.kv().txn(read(60)).await);
    assert_eq!(done.responses.len(), 60);
    let too_large = "etcdserver: request is too large";
    let answer = server.kv().txn(read(70)).await;
    refused(answer, Code::InvalidArgument, too_large);

    // What it writes itself counts, and nothing of it is written then.
    let mut ops = vec![op(Op::RequestPut(put("new", vec![b'y'; 1024 * 1024])))];
    ops.extend(vec![op(Op::RequestRange(one("new"))); 70]);
    let write = pb::TxnRequest {
        success: ops,
        ..Default::default()
    };
    refused(
        server.kv().txn(write).await,
        Code::InvalidArgument,
        too_large,
    );
    assert!(server.get("new").await.is_none());

    // The names alone are small.
    let names = pb::RangeRequest {
        keys_only: true,
        ..one("large")
    };
    let names = pb::TxnRequest {
        success: vec![op(Op::RequestRange(names)); 128],
        ..Default::default()
    };
    ok(server.kv().txn(names).await);

    // Everything there is can always be read once.
    for n in 0..80 {
        server.put(format!("k{n}"), vec![b'x'; 1024 * 1024]).await;
    }
    let whole = pb::TxnRequest {
        success: vec![op(Op::RequestRange(all()))],
        ..Default::default()
    };
    let done = ok(server.kv().txn(whole).await);
    let Some(Done::ResponseRange(whole)) = &done.responses[0].response else {
        panic!("a range is answered with a range");
    };
    assert_eq!(whole.kvs.len(), 81);
}

/// Comparing is reading too.
#[tokio::test]
async fn a_transaction_compares_so_much_at_most() {
    let server = Server::new();
    for n in 0..100_000 {
        server
            .store
            .writer()
            .kv_put(&put(format!("k{n}"), ""))
            .unwrap();
    }
    let there = pb::Compare {
        range_end: vec![0],
        result: compare::CompareResult::Greater.into(),
        target: compare::CompareTarget::Version.into(),
        key: vec![0],
        target_union: Some(compare::TargetUnion::Version(0)),
    };
    let ask = |many: usize| pb::TxnRequest {
        compare: vec![there.clone(); many],
        ..Default::default()
    };
    assert!(ok(server.kv().txn(ask(5)).await).succeeded);
    let too_large = "etcdserver: request is too large";
    let answer = server.kv().txn(ask(128)).await;
    refused(answer, Code::InvalidArgument, too_large);

    // So is counting, also in a revision in which there was nothing yet.
    let count = |many: usize| pb::TxnRequest {
        success: vec![
            op(Op::RequestRange(pb::RangeRequest {
                count_only: true,
                revision: 1,
                ..all()
            }));
            many
        ],
        ..Default::default()
    };
    ok(server.kv().txn(count(5)).await);
    let answer = server.kv().txn(count(128)).await;
    refused(answer, Code::InvalidArgument, too_large);
}
