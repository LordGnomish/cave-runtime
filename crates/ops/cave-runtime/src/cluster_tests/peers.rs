// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The nodes of the control plane among themselves.

use super::{Authority, CLUSTER, Running, code, get, message, new_cluster, send};
use crate::cluster::init;
use crate::cluster_runtime::ClusterRuntime;
use crate::cluster_tls;
use crate::raft_transport::Peer;
use base64::Engine as _;
use reqwest::Method;
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};
use tempfile::TempDir;

const PEER: [&str; 2] = ["pki/peer.crt", "pki/peer.key"];

fn peer_files(folder: &Path) -> [String; 2] {
    PEER.map(|file| fs::read_to_string(folder.join(file)).unwrap())
}

/// What the certificate for the other nodes says, as a port of the cluster
/// reads it.
fn says(folder: &Path) -> (String, Vec<String>) {
    let authority = cluster_tls::Authority::read(folder).unwrap();
    let who = authority.recognizes(&peer_files(folder)[0], Duration::ZERO);
    let who = who.unwrap();
    (who.user, who.groups)
}

fn node(number: u64) -> (String, Vec<String>) {
    let user = format!("system:cave-peer:{number}");
    (user, vec!["system:cave-peers".into()])
}

#[test]
fn init_makes_a_certificate_for_the_other_nodes() {
    let folder = TempDir::new().unwrap();
    init(
        folder.path(),
        CLUSTER,
        "127.0.0.1:0",
        "single",
        "",
        7,
        false,
    )
    .unwrap();
    assert_eq!(says(folder.path()), node(7));
}

/// A cluster from before has none. One that is there stays, as long as the
/// others take it for this node.
#[tokio::test]
async fn a_start_makes_a_certificate_if_there_is_none_that_fits() {
    let folder = TempDir::new().unwrap();
    new_cluster(folder.path());
    let first = peer_files(folder.path());
    let cluster = Running::on(folder).await;
    let folder = cluster.folder;
    assert_eq!(peer_files(folder.path()), first);

    let authority = Authority::of(folder.path());
    let group = &["system:cave-peers"][..];
    let soon = time::OffsetDateTime::now_utc() + time::Duration::days(20);
    let peer = |user: &str, by: &Authority, not_after| {
        by.certificate(user, group, |c| c.not_after = not_after)
    };
    let year = time::OffsetDateTime::now_utc() + time::Duration::days(300);
    let own = "system:cave-peer:1";
    for (what, replaced, there) in [
        ("none", true, None),
        ("a good one", false, Some(peer(own, &authority, year))),
        (
            "another node's",
            true,
            Some(peer("system:cave-peer:2", &authority, year)),
        ),
        (
            "nobody's",
            true,
            Some(peer("system:cave-peer", &authority, year)),
        ),
        (
            "one that ends soon",
            true,
            Some(peer(own, &authority, soon)),
        ),
        (
            "another authority's",
            true,
            Some(peer(own, &Authority::like(&authority), year)),
        ),
        (
            "no certificate",
            true,
            Some("-----BEGIN PRIVATE KEY-----".into()),
        ),
    ] {
        match &there {
            None => PEER.map(|file| fs::remove_file(folder.path().join(file)).unwrap()),
            Some(pem) => {
                let (certificate, key) = pem.split_at(pem.find("-----BEGIN PRIVATE").unwrap());
                let files = [certificate, key];
                [0, 1].map(|i| fs::write(folder.path().join(PEER[i]), files[i]).unwrap())
            }
        };
        let before = there.map(|_| peer_files(folder.path()));
        let runtime = ClusterRuntime::load(Some(folder.path())).await.unwrap();
        runtime.unwrap().open_ports().await.unwrap();
        assert_eq!(says(folder.path()), node(1), "{what}");
        let after = Some(peer_files(folder.path()));
        assert_eq!(before != after, replaced, "{what}");
    }
}

/// The key of the authority can be somewhere else. A cluster of one node has
/// nobody to talk to, and one of three cannot do without.
#[tokio::test]
async fn without_a_certificate_a_node_does_not_join_the_others() {
    for (peers, starts) in [("", true), ("2:127.0.0.1:1", false)] {
        let folder = TempDir::new().unwrap();
        let strategy = if peers.is_empty() { "single" } else { "multi" };
        init(
            folder.path(),
            CLUSTER,
            "127.0.0.1:0",
            strategy,
            peers,
            1,
            false,
        )
        .unwrap();
        for file in [PEER[0], PEER[1], "pki/ca.key"] {
            fs::remove_file(folder.path().join(file)).unwrap();
        }
        let runtime = ClusterRuntime::load(Some(folder.path())).await.unwrap();
        let opened = runtime.unwrap().open_ports().await;
        assert_eq!(opened.is_ok(), starts, "{peers}");
        if let Err(error) = opened {
            assert!(format!("{error:#}").contains("ca.key"), "{error:#}");
        }
    }
}

fn vote(candidate: u64, term: u64) -> Value {
    json!({
        "type": "RequestVote", "term": term, "candidate_id": candidate, "last_log_index": 0,
        "last_log_term": 0,
    })
}

fn append(leader: u64, term: u64) -> Value {
    json!({
        "type": "AppendEntries", "term": term, "leader_id": leader, "prev_log_index": 0,
        "prev_log_term": 0, "entries": [], "leader_commit": 0,
    })
}

fn add_member(from: u64) -> Value {
    json!({
        "type": "MemberAdd", "from": from,
        "new_peer": {"id": 9, "url": "https://192.0.2.9:6443"},
    })
}

fn heartbeat(from: u64, term: u64) -> Value {
    json!({"type": "Heartbeat", "from": from, "term": term, "sent_at_unix_ms": 0})
}

/// The number in a message is the one in the certificate of its sender.
#[tokio::test]
async fn a_node_speaks_for_itself() {
    let cluster = Running::new().await;
    let identity = |user: &str, group: &str| {
        let identity = cluster.authority().certificate(user, &[group], |_| {});
        cluster.client(Some(&identity))
    };
    let two = identity("system:cave-peer:2", "system:cave-peers");
    let rpc = cluster.api("/raft/rpc");
    let messages = cluster.api("/raft/message");
    let of_another = [
        (&rpc, vote(3, 5)),
        (&rpc, append(3, 5)),
        (&messages, heartbeat(3, 5)),
        (&messages, add_member(3)),
        (&messages, add_member(1)),
    ];
    for (url, body) in &of_another {
        let refused = send(&two, Method::POST, url, body).await;
        assert_eq!(refused.as_ref().unwrap().0, 403, "{body}");
        let message = message(refused);
        assert!(
            message.contains("\"system:cave-peer:2\" cannot speak for node"),
            "{message}"
        );
    }
    // Those of Raft have one way, and this is not it.
    for body in [vote(2, 5), append(2, 5)] {
        let (code, answer) = send(&two, Method::POST, &messages, &body).await.unwrap();
        assert_eq!(code, 422, "{body}");
        assert!(answer.to_string().contains("unknown variant"), "{answer}");
    }
    // None of it has been heard.
    let registry = &cluster.runtime.peer_registry;
    assert_eq!(registry.known_peer_ids(), [1]);
    {
        let core = cluster.runtime.raft.core.lock().await;
        assert_eq!(
            (core.current_term(), core.voted_for(), core.leader()),
            (0, None, None)
        );
    }

    for (url, body) in [
        (&messages, heartbeat(2, 4)),
        (&messages, add_member(2)),
        (&rpc, vote(2, 5)),
        (&rpc, append(2, 6)),
        (&messages, heartbeat(2, 7)),
    ] {
        assert_eq!(
            code(send(&two, Method::POST, url, &body).await),
            200,
            "{body}"
        );
    }
    assert_eq!(registry.known_peer_ids(), [1, 9]);
    // There is one term, that of Raft, and the list of the nodes has it.
    {
        let core = cluster.runtime.raft.core.lock().await;
        assert_eq!((core.current_term(), core.leader()), (6, Some(2)));
    }
    let members = cluster.api("/api/v1/cluster/members");
    let (_, members) = get(&cluster.administrator(), &members).await.unwrap();
    assert_eq!(members["current_term"], 6);
}

/// The largest change that etcd takes, from a leader.
#[tokio::test]
async fn a_node_takes_a_change_of_any_size() {
    let cluster = Running::new().await;
    let authority = cluster.authority();
    let two = authority.certificate("system:cave-peer:2", &["system:cave-peers"], |_| {});
    let two = cluster.client(Some(&two));
    let mut body = append(2, 1);
    let command = vec![b'x'; 1536 * 1024];
    body["entries"] = json!([{ "term": 1, "index": 1, "command": command }]);
    let rpc = cluster.api("/raft/rpc");
    let (code, answer) = send(&two, Method::POST, &rpc, &body).await.unwrap();
    assert_eq!((code, &answer["success"]), (200, &json!(true)), "{answer}");
    assert_eq!(cluster.runtime.raft.core.lock().await.log_len(), 1);
}

/// Neither the administrator nor a node of another kind is one of them.
#[tokio::test]
async fn only_a_node_of_the_control_plane_speaks_there() {
    let cluster = Running::new().await;
    let identity = |user: &str, group: &str| {
        let identity = cluster.authority().certificate(user, &[group], |_| {});
        cluster.client(Some(&identity))
    };
    let command = base64::engine::general_purpose::STANDARD.encode("{}");
    let proposal = json!({ "command_b64": command });
    for (who, client, expected) in [
        ("nobody", cluster.client(None), 401),
        ("the administrator", cluster.administrator(), 403),
        ("a master", identity("anybody", "system:masters"), 403),
        ("a worker", identity("system:node:2", "system:nodes"), 403),
        (
            "a name alone",
            identity("system:cave-peer:2", "developers"),
            403,
        ),
        ("a group alone", identity("alice", "system:cave-peers"), 403),
        // It is not the leader, so it is told so.
        (
            "a node",
            identity("system:cave-peer:2", "system:cave-peers"),
            409,
        ),
    ] {
        let url = cluster.api("/api/v1/cluster/propose");
        let answer = send(&client, Method::POST, &url, &proposal).await;
        assert_eq!(code(answer), expected, "{who}");
        if expected != 409 {
            for (path, body) in [
                ("/raft/rpc", vote(2, 1)),
                ("/raft/message", heartbeat(2, 1)),
            ] {
                let answer = send(&client, Method::POST, &cluster.api(path), &body).await;
                assert_eq!(code(answer), expected, "{who} {path}");
            }
        }
    }
    let core = cluster.runtime.raft.core.lock().await;
    assert_eq!(core.current_term(), 0);
}

/// What one node of several has promised to the others is not forgotten: without
/// it there is no start.
#[tokio::test]
async fn a_node_that_cannot_read_what_it_has_promised_does_not_start() {
    let folder = TempDir::new().unwrap();
    let peers = "2:127.0.0.1:1,3:127.0.0.1:2";
    init(
        folder.path(),
        CLUSTER,
        "127.0.0.1:0",
        "multi",
        peers,
        1,
        false,
    )
    .unwrap();
    let state = folder.path().join("raft/state.bin");
    fs::create_dir(folder.path().join("raft")).unwrap();
    fs::write(&state, "{").unwrap();
    let Err(error) = ClusterRuntime::load(Some(folder.path())).await else {
        panic!("it starts");
    };
    let error = format!("{error:#}");
    assert!(error.contains(state.to_str().unwrap()), "{error}");
    assert_eq!(fs::read_to_string(&state).unwrap(), "{");
    // Without the file it is a new node.
    fs::remove_file(&state).unwrap();
    assert!(ClusterRuntime::load(Some(folder.path())).await.is_ok());
}

/// Three nodes that know each other by their certificates choose a leader, and
/// what is written there is on all of them.
#[tokio::test(flavor = "multi_thread")]
async fn three_nodes_work_together() {
    let mut nodes: Vec<Running> = Vec::new();
    for number in 1..=3u64 {
        let folder = TempDir::new().unwrap();
        if let Some(first) = nodes.first() {
            fs::create_dir_all(folder.path().join("pki")).unwrap();
            for name in ["pki/ca.crt", "pki/ca.key"] {
                fs::copy(first.folder.path().join(name), folder.path().join(name)).unwrap();
            }
        }
        // Where the others are is known only when they run.
        let others: Vec<String> = (1..=3)
            .filter(|other| *other != number)
            .map(|other| format!("{other}:127.0.0.1:1"))
            .collect();
        let others = others.join(",");
        init(
            folder.path(),
            CLUSTER,
            "127.0.0.1:0",
            "multi",
            &others,
            number,
            true,
        )
        .unwrap();
        nodes.push(Running::on(folder).await);
    }
    for node in &nodes {
        for (number, other) in (1..).zip(&nodes) {
            let url = other.api("");
            node.runtime
                .peer_registry
                .add_peer(Peer { id: number, url });
        }
    }

    // One of them becomes the leader and takes it. On a busy computer it can lose
    // its place again before the others have the entry; a client asks again then.
    let admin = nodes[0].administrator();
    let base64 = base64::engine::general_purpose::STANDARD;
    let (key, value) = (base64.encode("/a"), base64.encode("1"));
    let put = json!({ "key": key, "value": value });
    let begin = Instant::now();
    'taken: loop {
        for node in &nodes {
            let url = node.etcd("/api/etcd/v3/kv/put");
            match code(send(&admin, Method::POST, &url, &put).await) {
                200 => break 'taken,
                503 | 504 => {}
                other => panic!("{other}"),
            }
        }
        assert!(begin.elapsed() < Duration::from_secs(90), "no leader");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    for node in &nodes {
        let mut count = Value::Null;
        for _ in 0..100 {
            let url = node.etcd("/api/etcd/v3/kv/range");
            let (_, found) = send(&admin, Method::POST, &url, &json!({ "key": key }))
                .await
                .unwrap();
            count = found["count"].clone();
            if count == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(count, 1);
    }
    // The heartbeats arrive as well, also those between two that follow.
    let heard = async |node: &Running| {
        let url = node.api("/api/v1/cluster/members");
        let (_, members) = get(&admin, &url).await.unwrap();
        let members = members["members"].as_array().unwrap().clone();
        assert_eq!(members.len(), 3);
        members
            .iter()
            .all(|m| m["is_local"] == true || m["last_seen_unix_ms"] != 0)
    };
    for node in &nodes {
        let mut tries = 0;
        while !heard(node).await {
            tries += 1;
            assert!(tries < 100, "{:?} hears nothing", node.ports);
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

/// What a node talks to the others with: it takes a host for the one in the
/// address only with a certificate of this authority that names it.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_node_talks_only_to_the_host_in_the_address() {
    let folder = TempDir::new().unwrap();
    new_cluster(folder.path());
    // It listens at an address that its certificate does not name.
    let file = folder.path().join("cluster.json");
    let manifest = fs::read_to_string(&file).unwrap();
    fs::write(&file, manifest.replace("127.0.0.1:0", "127.0.0.2:0")).unwrap();
    let elsewhere = Running::on(folder).await;
    let there = Running::new().await;

    let identity = |cluster: &Running| cluster.certificate_of("peer");
    let of = |cluster: &Running, identity: &str| {
        let ca = fs::read_to_string(cluster.folder.path().join("pki/ca.crt")).unwrap();
        cluster_tls::client(&ca, Some(identity), Duration::from_secs(20)).unwrap()
    };
    let healthz = |cluster: &Running| cluster.api("/healthz");
    let client = of(&there, &identity(&there));
    assert_eq!(code(get(&client, &healthz(&there)).await), 200);
    let refused = get(&client, &healthz(&elsewhere)).await.unwrap_err();
    // Both authorities have the same name, and it is not the same one.
    assert!(refused.contains("BadSignature"), "{refused}");
    let client = of(&elsewhere, &identity(&elsewhere));
    let refused = get(&client, &healthz(&elsewhere)).await.unwrap_err();
    assert!(refused.contains("NotValidForName"), "{refused}");
    // Not without TLS either.
    let plain = healthz(&there).replace("https:", "http:");
    assert!(get(&client, &plain).await.is_err());
}
