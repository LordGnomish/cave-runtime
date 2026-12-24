// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Where writes go through Raft.

use super::*;
use cave_etcd::models::{DeleteRangeRequest, PutRequest};
use cave_etcd::raft_bridge::{RaftBridge, RaftBridgeError};

/// Carries out at once what it is given, if it leads.
pub struct Bridge {
    store: std::sync::OnceLock<Arc<KvStore>>,
    leader: Option<&'static str>,
}

impl std::fmt::Debug for Bridge {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("Bridge")
    }
}

impl Bridge {
    /// A server with it, which leads unless there is another leader.
    pub fn server(leader: Option<&'static str>) -> Server {
        let store = std::sync::OnceLock::new();
        let bridge = Arc::new(Self { store, leader });
        let server = Server::with(Some(bridge.clone()));
        let _ = bridge.store.set(server.store.clone());
        server
    }

    fn leading(&self) -> Result<&KvStore, RaftBridgeError> {
        match self.leader {
            None => Ok(self.store.get().unwrap()),
            Some(url) => Err(RaftBridgeError::NotLeader {
                leader_url: Some(url.into()).filter(|url: &String| !url.is_empty()),
            }),
        }
    }
}

#[tonic::async_trait]
impl RaftBridge for Bridge {
    fn is_leader(&self) -> bool {
        self.leader.is_none()
    }

    fn leader_url(&self) -> Option<String> {
        self.leader.map(Into::into)
    }

    async fn propose_put(
        &self,
        key: String,
        value: String,
        lease: Option<i64>,
    ) -> Result<(), RaftBridgeError> {
        self.leading()?.put(&PutRequest {
            key,
            value,
            lease,
            prev_kv: false,
        });
        Ok(())
    }

    async fn propose_delete(
        &self,
        key: String,
        range_end: Option<String>,
    ) -> Result<(), RaftBridgeError> {
        self.leading()?.delete_range(&DeleteRangeRequest {
            key,
            range_end,
            prev_kv: false,
        });
        Ok(())
    }
}

#[tokio::test]
async fn a_put_and_a_delete_go_through_raft() {
    let server = Bridge::server(None);
    assert_eq!(server.put("a", "1").await, 2);
    server.put("b", "1").await;
    assert_eq!(server.get("a").await.as_deref(), Some(&b"1"[..]));
    let delete = pb::DeleteRangeRequest {
        key: b"a".to_vec(),
        range_end: b"c".to_vec(),
        ..Default::default()
    };
    let deleted = ok(server.kv().delete_range(delete).await);
    assert_eq!((deleted.deleted, revision(&deleted.header)), (2, 4));
    assert_eq!(server.range(all()).await.count, 0);
}

/// All keys there are text, so the first text behind an end limits the same
/// range.
#[tokio::test]
async fn a_delete_can_end_at_bytes_that_are_no_text() {
    let server = Bridge::server(None);
    for key in ["\u{43f}", "\u{43f}1", "\u{440}", "\u{10ffff}"] {
        server.put(key, "1").await;
    }
    let delete = |key: &str, range_end: &[u8]| {
        let delete = pb::DeleteRangeRequest {
            key: key.into(),
            range_end: range_end.to_vec(),
            ..Default::default()
        };
        let mut client = server.kv();
        async move { ok(client.delete_range(delete).await).deleted }
    };
    // What `--prefix` makes of `п`.
    assert_eq!(delete("\u{43f}", b"\xd0\xc0").await, 2);
    assert_eq!(server.range(all()).await.count, 2);
    // There is no text behind this one.
    assert_eq!(delete("\u{10ffff}", b"\xf5").await, 1);
    assert_eq!(texts(&server.range(all()).await.kvs), ["\u{440}=1"]);
}

/// One node that did it alone would have other keys than the rest from then on.
#[tokio::test]
async fn what_raft_does_not_carry_is_refused() {
    let server = Bridge::server(None);
    let txn = pb::TxnRequest {
        success: vec![op(Op::RequestPut(put("a", "1")))],
        ..Default::default()
    };
    let previous = pb::PutRequest {
        prev_kv: true,
        ..put("a", "1")
    };
    let grant = pb::LeaseGrantRequest { ttl: 60, id: 1 };
    let refusals = [
        server.kv().txn(txn).await.err(),
        server.kv().put(previous).await.err(),
        server.kv().put(put("a", b"\xff")).await.err(),
        server.kv().put(put(b"\xff", "1")).await.err(),
        server.lease().lease_grant(grant).await.err(),
        server
            .auth()
            .auth_enable(pb::AuthEnableRequest {})
            .await
            .err(),
    ];
    for (n, refusal) in refusals.into_iter().enumerate() {
        let refusal = refusal.unwrap_or_else(|| panic!("{n} is not refused"));
        assert_eq!(refusal.code(), Code::Unimplemented, "{n}");
    }
    let found = server.range(all()).await;
    assert_eq!((found.count, revision(&found.header)), (0, 1));
}

#[tokio::test]
async fn a_node_that_does_not_lead_says_so() {
    let leader = "https://192.0.2.1:6443";
    let server = Bridge::server(Some(leader));
    let mut members = server.store.member_list().members;
    members[0].peer_urls = vec![leader.into()];
    members[0].id = 9;
    server.store.set_members(members, 2);
    let text = "etcdserver: not leader";
    let answer = server.kv().put(put("a", "1")).await;
    refused(answer, Code::FailedPrecondition, text);
    let status = ok(server.maintenance().status(pb::StatusRequest {}).await);
    assert_eq!(status.leader, 9);

    // In an election there is none.
    let server = Bridge::server(Some(""));
    let answer = server.kv().put(put("a", "1")).await;
    refused(answer, Code::Unavailable, "etcdserver: no leader");
    let status = ok(server.maintenance().status(pb::StatusRequest {}).await);
    assert_eq!(
        (status.leader, status.errors),
        (0, vec!["etcdserver: no leader".into()])
    );
}
