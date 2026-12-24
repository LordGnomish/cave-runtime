// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! `KV.RangeStream`: a list that comes in parts. The parts are those that etcd
//! gave for the same keys.

use super::users::with_users;
use super::*;
use cave_etcd::pb::range_request::{SortOrder, SortTarget};

const COMPACTED: &str = "etcdserver: mvcc: required revision has been compacted";

async fn numbered(count: usize) -> Server {
    let server = Server::new();
    for n in 0..count {
        server.put(format!("k{n:04}"), n.to_string()).await;
    }
    server
}

type Parts = tonic::Streaming<pb::RangeStreamResponse>;

async fn next(parts: &mut Parts) -> Result<Option<pb::RangeResponse>, Status> {
    let part = parts.message().await?;
    Ok(part.map(|part| part.range_response.expect("a part is an answer")))
}

async fn parts(server: &Server, req: pb::RangeRequest) -> Vec<pb::RangeResponse> {
    let mut stream = ok(server.kv().range_stream(req).await);
    let mut parts = Vec::new();
    while let Some(part) = next(&mut stream).await.unwrap() {
        parts.push(part);
    }
    parts
}

fn sizes(parts: &[pb::RangeResponse]) -> Vec<usize> {
    parts.iter().map(|part| part.kvs.len()).collect()
}

/// `proto.Merge` of all parts.
fn merged(parts: Vec<pb::RangeResponse>) -> pb::RangeResponse {
    let mut whole = pb::RangeResponse::default();
    for part in parts {
        whole.kvs.extend(part.kvs);
        whole.header = whole.header.or(part.header);
        whole.more |= part.more;
        whole.count += part.count;
    }
    whole
}

#[tokio::test]
async fn the_parts_of_a_list_are_the_list() {
    let server = numbered(44).await;
    let limited = |limit| pb::RangeRequest { limit, ..all() };
    for (limit, expected) in [
        (0, vec![10, 20, 14]),
        (1, vec![1]),
        (10, vec![10]),
        (11, vec![10, 1]),
        (43, vec![10, 20, 13]),
        (44, vec![10, 20, 14]),
        (100, vec![10, 20, 14]),
        (-1, vec![44]),
    ] {
        let found = parts(&server, limited(limit)).await;
        assert_eq!(sizes(&found), expected, "{limit}");
        // Only the last part says how many there are, and at which revision.
        for part in &found[..found.len() - 1] {
            assert_eq!((part.header, part.more, part.count), (None, false, 0));
        }
        assert_eq!(merged(found), server.range(limited(limit)).await, "{limit}");
    }
    for req in [
        pb::RangeRequest {
            count_only: true,
            ..all()
        },
        pb::RangeRequest {
            keys_only: true,
            ..all()
        },
        pb::RangeRequest {
            revision: 20,
            limit: 15,
            ..all()
        },
        pb::RangeRequest {
            sort_order: SortOrder::Ascend.into(),
            ..all()
        },
        one("k0001"),
        one("nothing"),
    ] {
        let found = parts(&server, req.clone()).await;
        assert_eq!(merged(found), server.range(req.clone()).await, "{req:?}");
    }
}

/// `adjustChunkLimit`: a part has about as many bytes as a request may have.
#[tokio::test]
async fn a_part_is_about_as_large_as_a_request() {
    let server = Server::new();
    for n in 0..60 {
        server.put(format!("k{n:02}"), vec![b'x'; 200_000]).await;
    }
    let found = parts(&server, all()).await;
    assert_eq!(sizes(&found), [10, 10, 10, 10, 10, 10]);
    let server = Server::new();
    for n in 0..12 {
        server.put(format!("k{n:02}"), vec![b'x'; 1_000_000]).await;
    }
    let found = parts(&server, all()).await;
    assert_eq!(sizes(&found), [10, 2]);
    let server = Server::new();
    for n in 0..24 {
        server.put(format!("k{n:02}"), vec![b'x'; 500_000]).await;
    }
    assert_eq!(sizes(&parts(&server, all()).await), [10, 5, 5, 4]);
}

/// The whole list is of the revision in which it began.
#[tokio::test]
async fn a_list_in_parts_is_of_one_revision() {
    let server = numbered(4000).await;
    let whole = server.range(all()).await;
    let mut stream = ok(server.kv().range_stream(all()).await);
    let mut found = vec![next(&mut stream).await.unwrap().unwrap()];
    server.put("k3999", "changed").await;
    server.put("l", "new").await;
    server.delete("k3000", "").await;
    while let Some(part) = next(&mut stream).await.unwrap() {
        found.push(part);
    }
    assert_eq!(merged(found), whole);
}

/// What is compacted before the list has come to its end is missing, and that is
/// said.
#[tokio::test]
async fn a_list_whose_revision_is_compacted_ends_with_an_error() {
    // More than fits into what is on its way.
    let server = Server::new();
    for n in 0..400 {
        server.put(format!("k{n:04}"), vec![b'x'; 100_000]).await;
    }
    let mut stream = ok(server.kv().range_stream(all()).await);
    next(&mut stream).await.unwrap().unwrap();
    let last = server.put("k0399", "changed").await;
    ok(server.compact(last).await);
    let error = loop {
        match next(&mut stream).await {
            Ok(Some(_)) => {}
            Ok(None) => panic!("the list has an end and is not whole"),
            Err(error) => break error,
        }
    };
    assert_eq!(
        (error.code(), error.message()),
        (Code::OutOfRange, COMPACTED)
    );
}

/// `checkRangeStreamRequest`.
#[tokio::test]
async fn a_list_in_parts_has_the_order_of_the_keys() {
    let server = numbered(3).await;
    ok(server.compact(3).await);
    let ask = |change: fn(&mut pb::RangeRequest)| {
        let mut req = all();
        change(&mut req);
        let mut client = server.kv();
        async move { client.range_stream(req).await }
    };
    let order = "RangeStream does not support custom sort orders";
    let descend = |req: &mut pb::RangeRequest| req.sort_order = SortOrder::Descend.into();
    refused(ask(descend).await, Code::Unimplemented, order);
    let by_version = |req: &mut pb::RangeRequest| {
        req.sort_order = SortOrder::Ascend.into();
        req.sort_target = SortTarget::Version.into();
    };
    refused(ask(by_version).await, Code::Unimplemented, order);
    let filters = "RangeStream does not support revision filters";
    let bounds: [fn(&mut pb::RangeRequest); 4] = [
        |req| req.min_mod_revision = 1,
        |req| req.max_mod_revision = 1,
        |req| req.min_create_revision = 1,
        |req| req.max_create_revision = 1,
    ];
    for bound in bounds {
        refused(ask(bound).await, Code::Unimplemented, filters);
    }
    let no_key = "etcdserver: key is not provided";
    let answer = ask(|req| req.key.clear()).await;
    refused(answer, Code::InvalidArgument, no_key);
    let answer = ask(|req| req.revision = 2).await;
    refused(answer, Code::OutOfRange, COMPACTED);
    let future = "etcdserver: mvcc: required revision is a future revision";
    let answer = ask(|req| req.revision = 9).await;
    refused(answer, Code::OutOfRange, future);
}

#[tokio::test]
async fn a_list_in_parts_is_for_those_who_may_read_it() {
    let (server, root, ann) = with_users().await;
    for n in 0..400 {
        let large = put(format!("/foo/{n:04}"), vec![b'x'; 100_000]);
        ok(server.kv().put(with(&root, large)).await);
    }
    let within = pb::RangeRequest {
        range_end: "/foo0".into(),
        ..one("/foo/")
    };
    let denied = "etcdserver: permission denied";
    let answer = server.kv().range_stream(with(&ann, all())).await;
    refused(answer, Code::PermissionDenied, denied);
    let answer = server.kv().range_stream(within.clone()).await;
    refused(
        answer,
        Code::InvalidArgument,
        "etcdserver: user name is empty",
    );
    let mut stream = ok(server.kv().range_stream(with(&ann, within)).await);
    next(&mut stream).await.unwrap().unwrap();
    // What comes after a permission has ended is not sent.
    let revoke = pb::AuthUserRevokeRoleRequest {
        name: "foo".into(),
        role: "foo".into(),
    };
    ok(server.auth().user_revoke_role(with(&root, revoke)).await);
    let mut keys = 0;
    let error = loop {
        match next(&mut stream).await {
            Ok(Some(part)) => keys += part.kvs.len(),
            Ok(None) => panic!("the list came to its end"),
            Err(error) => break error,
        }
    };
    assert_eq!(
        (error.code(), error.message()),
        (Code::PermissionDenied, denied)
    );
    assert!(keys < 200, "{keys}");
}
