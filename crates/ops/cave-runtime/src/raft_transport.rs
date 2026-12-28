// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What the nodes of a control plane know of each other.
//!
//! * [`PeerRegistry`] has the number and the address of every node, and when this one
//!   has heard it last. It begins with those in `cluster.json`.
//! * Every second a node tells the others that it is there ([`heartbeat_loop`]).
//! * `POST /raft/message` takes that, and that there is a new node. The number in a
//!   message is the one in the certificate of the node that sends it
//!   ([`Peer`](crate::cluster_access::Peer)).
//! * `GET /api/v1/cluster/members` is for operators: whom this node knows.
//!
//! Who leads and what counts as kept is decided elsewhere ([`crate::raft_core`],
//! [`crate::raft_driver`]), and the term here is the one from there. A node that a
//! message has added is heard and shown, and nothing more: the nodes that vote are
//! those in `cluster.json`.

use crate::cluster_access;
use crate::raft_driver::RaftHandle;
use axum::Json;
use axum::extract::State;
use cave_apiserver::access::Refusal;
use dashmap::DashMap;
use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};
use tracing::{debug, info, warn};

/// Cluster-unique node identifier. Single-node clusters always use `1`.
pub type NodeId = u64;

/// One peer's advertise endpoint. `url` is the full base URL (`https://...:6443`)
/// — heartbeats hit `<url>/raft/message`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Peer {
    pub id: NodeId,
    pub url: String,
}

/// The messages beside those of Raft, which are in [`crate::raft_driver`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum RaftMessage {
    /// The term is for whoever reads it: a node takes a new one from Raft alone.
    Heartbeat {
        from: NodeId,
        term: u64,
        sent_at_unix_ms: i64,
    },
    MemberAdd {
        from: NodeId,
        new_peer: Peer,
    },
}

impl RaftMessage {
    /// The node that the message says it is from.
    fn from(&self) -> NodeId {
        match self {
            Self::Heartbeat { from, .. } | Self::MemberAdd { from, .. } => *from,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RaftAck {
    pub from: NodeId,
    pub term: u64,
    pub success: bool,
    pub reason: String,
}

/// Lookup of every peer the local node has been told about. Includes the
/// local node itself so a single API call returns the full membership.
#[derive(Default)]
pub struct PeerRegistry {
    pub local_id: NodeId,
    pub local_url: String,
    /// `node_id → (Peer, last_seen_unix_ms)`. `last_seen_unix_ms = 0` means
    /// "never heard from since registry creation".
    inner: DashMap<NodeId, (Peer, i64)>,
}

impl PeerRegistry {
    pub fn new(local_id: NodeId, local_url: String) -> Self {
        let me = Self {
            local_id,
            local_url: local_url.clone(),
            inner: DashMap::new(),
        };
        // Local node always present.
        me.inner.insert(
            local_id,
            (
                Peer {
                    id: local_id,
                    url: local_url,
                },
                now_unix_ms(),
            ),
        );
        me
    }

    pub fn add_peer(&self, peer: Peer) {
        self.inner.insert(peer.id, (peer, 0));
    }

    pub fn note_heartbeat(&self, from: NodeId) {
        if let Some(mut entry) = self.inner.get_mut(&from) {
            entry.1 = now_unix_ms();
        }
    }

    pub fn snapshot(&self) -> Vec<MembersRow> {
        let mut out: Vec<MembersRow> = self
            .inner
            .iter()
            .map(|kv| MembersRow {
                id: kv.value().0.id,
                url: kv.value().0.url.clone(),
                last_seen_unix_ms: kv.value().1,
                is_local: kv.value().0.id == self.local_id,
            })
            .collect();
        out.sort_by_key(|r| r.id);
        out
    }

    #[cfg(test)]
    pub fn known_peer_ids(&self) -> Vec<NodeId> {
        let mut ids: Vec<_> = self.inner.iter().map(|kv| *kv.key()).collect();
        ids.sort();
        ids
    }

    /// HTTPS URL the bridge can suggest to a client retrying a write
    /// against a known leader. `None` if the registry has not seen
    /// the node yet (partition / cold start).
    pub fn url_for(&self, node_id: NodeId) -> Option<String> {
        self.inner.get(&node_id).map(|kv| kv.value().0.url.clone())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MembersRow {
    pub id: NodeId,
    pub url: String,
    pub last_seen_unix_ms: i64,
    pub is_local: bool,
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

// ── Wire handlers ──────────────────────────────────────────────────────────

pub async fn handle_raft_message(
    peer: cluster_access::Peer,
    State(raft): State<RaftHandle>,
    Json(msg): Json<RaftMessage>,
) -> Result<Json<RaftAck>, Refusal> {
    peer.speaks_for(msg.from())?;
    let reason = match msg {
        RaftMessage::Heartbeat { from, .. } => {
            raft.registry.note_heartbeat(from);
            "heartbeat acked"
        }
        RaftMessage::MemberAdd { from, new_peer } => {
            info!(from, peer = ?new_peer, "peer added to registry");
            raft.registry.add_peer(new_peer);
            "peer registered"
        }
    };
    Ok(Json(RaftAck {
        from: raft.registry.local_id,
        term: raft.core.lock().await.current_term(),
        success: true,
        reason: reason.into(),
    }))
}

pub async fn handle_members(State(raft): State<RaftHandle>) -> Json<MembersListResponse> {
    Json(MembersListResponse {
        cluster_id: 0,
        local_id: raft.registry.local_id,
        current_term: raft.core.lock().await.current_term(),
        members: raft.registry.snapshot(),
    })
}

#[derive(Debug, Serialize)]
pub struct MembersListResponse {
    pub cluster_id: u64,
    pub local_id: NodeId,
    pub current_term: u64,
    pub members: Vec<MembersRow>,
}

// ── Heartbeat driver ──────────────────────────────────────────────────────

/// Every second a `Heartbeat` to every known peer except the local node. If one
/// is not there the next one follows, so a failure is only logged.
///
/// `client` shows the certificate of this node and checks that the other side
/// is the host in the address of the peer (`cluster_tls::client`).
pub async fn heartbeat_loop(raft: RaftHandle, client: reqwest::Client) {
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(1));
    tick.tick().await;
    loop {
        tick.tick().await;
        let snapshot = raft.registry.snapshot();
        let term = raft.core.lock().await.current_term();
        let msg = RaftMessage::Heartbeat {
            from: raft.registry.local_id,
            term,
            sent_at_unix_ms: now_unix_ms(),
        };
        for row in snapshot {
            if row.is_local {
                continue;
            }
            let url = format!("{}/raft/message", row.url.trim_end_matches('/'));
            let body = msg.clone();
            let client_ = client.clone();
            tokio::spawn(async move {
                match client_.post(&url).json(&body).send().await {
                    Ok(resp) if resp.status().is_success() => {}
                    Ok(resp) => warn!(url, status = %resp.status(), "heartbeat non-2xx"),
                    Err(e) => debug!(url, error = %e, "heartbeat send failed"),
                }
            });
        }
    }
}

// ── Tests ──────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raft_core::RaftCore;
    use std::sync::Arc;
    use tokio::sync::Mutex;

    /// The node 1, which is in term 1 of Raft.
    fn node(registry: Arc<PeerRegistry>) -> RaftHandle {
        let folder = tempfile::TempDir::new().unwrap();
        let now = std::time::Instant::now();
        let mut core = RaftCore::new_for_test(1, vec![1, 2, 3], folder.path(), now);
        core.become_candidate_for_test(now);
        let core = Arc::new(Mutex::new(core));
        RaftHandle { core, registry }
    }

    #[test]
    fn registry_seeds_with_local_node() {
        let r = PeerRegistry::new(1, "https://127.0.0.1:6443".into());
        let snap = r.snapshot();
        assert_eq!(snap.len(), 1);
        assert!(snap[0].is_local);
        assert_eq!(snap[0].id, 1);
        assert_eq!(snap[0].url, "https://127.0.0.1:6443");
    }

    #[test]
    fn add_peer_grows_registry_and_sorts_by_id() {
        let r = PeerRegistry::new(1, "https://node-1:6443".into());
        r.add_peer(Peer {
            id: 3,
            url: "https://node-3:6443".into(),
        });
        r.add_peer(Peer {
            id: 2,
            url: "https://node-2:6443".into(),
        });
        let snap = r.snapshot();
        assert_eq!(snap.len(), 3);
        assert_eq!(snap.iter().map(|m| m.id).collect::<Vec<_>>(), vec![1, 2, 3]);
    }

    #[test]
    fn note_heartbeat_updates_last_seen_for_known_peer() {
        let r = PeerRegistry::new(1, "https://node-1:6443".into());
        r.add_peer(Peer {
            id: 2,
            url: "https://node-2:6443".into(),
        });
        // Initially last_seen=0 for peer 2.
        assert_eq!(r.snapshot()[1].last_seen_unix_ms, 0);
        r.note_heartbeat(2);
        assert!(r.snapshot()[1].last_seen_unix_ms > 0);
    }

    #[test]
    fn note_heartbeat_unknown_peer_is_noop() {
        let r = PeerRegistry::new(1, "https://node-1:6443".into());
        r.note_heartbeat(42); // never registered
        assert_eq!(r.snapshot().len(), 1);
    }

    #[test]
    fn message_envelope_serde_roundtrips() {
        let msg = RaftMessage::Heartbeat {
            from: 7,
            term: 12,
            sent_at_unix_ms: 1_700_000_000_000,
        };
        let s = serde_json::to_string(&msg).unwrap();
        assert!(s.contains(r#""type":"Heartbeat""#));
        let back: RaftMessage = serde_json::from_str(&s).unwrap();
        match back {
            RaftMessage::Heartbeat { from, term, .. } => {
                assert_eq!(from, 7);
                assert_eq!(term, 12);
            }
            _ => panic!("unexpected variant"),
        }
    }

    /// A heartbeat is no message of Raft, so it says nothing about the term.
    #[tokio::test]
    async fn handle_heartbeat_notes_the_peer_and_answers_with_the_term_of_raft() {
        let registry = Arc::new(PeerRegistry::new(1, "https://local:6443".into()));
        registry.add_peer(Peer {
            id: 2,
            url: "https://peer:6443".into(),
        });
        let raft = node(registry.clone());
        let ack = handle_raft_message(
            cluster_access::Peer::number(2),
            State(raft.clone()),
            Json(RaftMessage::Heartbeat {
                from: 2,
                term: 42,
                sent_at_unix_ms: 0,
            }),
        )
        .await
        .unwrap();
        assert!(ack.success);
        assert_eq!(ack.term, 1);
        assert_eq!(raft.core.lock().await.current_term(), 1);
        assert!(registry.snapshot()[1].last_seen_unix_ms > 0);
    }

    #[tokio::test]
    async fn handle_member_add_grows_registry() {
        let registry = Arc::new(PeerRegistry::new(1, "https://local:6443".into()));
        let _ = handle_raft_message(
            cluster_access::Peer::number(1),
            State(node(registry.clone())),
            Json(RaftMessage::MemberAdd {
                from: 1,
                new_peer: Peer {
                    id: 7,
                    url: "https://added:6443".into(),
                },
            }),
        )
        .await
        .unwrap();
        let snap = registry.snapshot();
        assert!(snap.iter().any(|m| m.id == 7));
    }

    #[tokio::test]
    async fn handle_members_returns_local_and_peers() {
        let registry = Arc::new(PeerRegistry::new(1, "https://local:6443".into()));
        registry.add_peer(Peer {
            id: 2,
            url: "https://peer-2:6443".into(),
        });
        registry.add_peer(Peer {
            id: 3,
            url: "https://peer-3:6443".into(),
        });
        let resp = handle_members(State(node(registry))).await.0;
        assert_eq!(resp.local_id, 1);
        assert_eq!(resp.current_term, 1);
        assert_eq!(resp.members.len(), 3);
        let ids: Vec<_> = resp.members.iter().map(|m| m.id).collect();
        assert_eq!(ids, vec![1, 2, 3]);
    }
}
