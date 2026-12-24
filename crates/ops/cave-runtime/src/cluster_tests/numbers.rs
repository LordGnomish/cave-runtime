// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What a cluster measures: its files, and Raft.

use super::*;
use crate::metrics::raft::Raft;
use crate::metrics::tests::{text, value};
use crate::raft_apply::{ApplyNotifier, WriteError, propose_and_wait};
use crate::raft_command::RaftCommand;
use crate::raft_core::{AppendEntriesArgs, LogEntry, RaftCore, RequestVoteArgs};
use crate::raft_driver::{RaftHandle, run_driver};
use serde_json::json;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::Mutex;

/// A node of three, of which nobody has heard of the others.
fn one_of_three(folder: &Path) {
    let peers = "2:127.0.0.1:1,3:127.0.0.1:2";
    init(folder, CLUSTER, "127.0.0.1:0", "multi", peers, 1, false).unwrap();
}

async fn load(folder: &Path) -> ClusterRuntime {
    let loaded = ClusterRuntime::load(Some(folder)).await;
    loaded.unwrap().expect("a cluster")
}

#[tokio::test]
async fn a_change_is_seen_in_the_numbers_of_the_log() {
    let cluster = Running::new().await;
    let part = &cluster.runtime.numbers.part;
    let written = "etcd_disk_wal_write_bytes_total";
    let syncs = "etcd_disk_wal_fsync_duration_seconds_count";
    let of = |name: &str| value(&text(part), name).unwrap_or_else(|| panic!("no {name}"));
    let before = (of(written), of(syncs));

    let put = json!({"key": "a2V5", "value": "dmFsdWU="});
    let url = cluster.etcd("/api/etcd/v3/kv/put");
    let answer = send(&cluster.administrator(), Method::POST, &url, &put).await;
    assert_eq!(code(answer), 200);

    // The answer comes when it is on the disk.
    assert!(of(written) > before.0 + 8.0);
    assert!(of(syncs) > before.1);
    let failures = r#"cave_store_write_failures_total{store="etcd"}"#;
    assert_eq!(of(failures), 0.0);

    // As the file system has it.
    let log = r#"cave_store_file_size_bytes{file="etcd/wal.log"}"#;
    let length = fs::metadata(cluster.folder.path().join("etcd/wal.log"));
    assert_eq!(of(log), length.unwrap().len() as f64);
    let snapshot = r#"cave_store_file_modified_timestamp_seconds{file="etcd/snapshot.bin"}"#;
    let now = chrono::Utc::now().timestamp() as f64;
    assert!((now - of(snapshot)).abs() < 60.0);
    let (free, size) = (
        of("cave_data_folder_free_bytes"),
        of("cave_data_folder_size_bytes"),
    );
    assert!(0.0 < free && free <= size, "{free} of {size}");
}

/// As the original has it, for the same people as everything else there.
#[tokio::test]
async fn the_port_of_etcd_shows_what_etcd_shows() {
    let cluster = Running::new().await;
    let url = cluster.etcd("/metrics");
    let (code, numbers) = get(&cluster.administrator(), &url).await.unwrap();
    assert_eq!(code, 200);
    let numbers = numbers.as_str().unwrap();
    for name in [
        r#"etcd_server_id{server_id="1"}"#,
        "etcd_server_has_leader",
        "etcd_mvcc_put_total",
        "process_open_fds",
    ] {
        assert!(value(numbers, name).is_some(), "{name}");
    }
    assert!(!numbers.contains("cave_http_"));

    let authority = cluster.authority();
    let somebody = cluster.client(Some(&authority.certificate("somebody", &[], |_| {})));
    assert_eq!(super::code(get(&somebody, &url).await), 403);
    get(&cluster.client(None), &url).await.unwrap_err();
}

#[tokio::test]
async fn the_ends_of_the_certificates_are_those_in_the_files() {
    let folder = TempDir::new().unwrap();
    new_cluster(folder.path());
    let authority = Authority::of(folder.path());
    let soon = time::OffsetDateTime::now_utc() + time::Duration::days(3);
    let short = authority.certificate("somebody", &[], |c| c.not_after = soon);
    fs::write(folder.path().join("pki/admin.crt"), short).unwrap();
    // Each that is there has one.
    let numbers = text(&load(folder.path()).await.numbers.part);
    let files = fs::read_dir(folder.path().join("pki")).unwrap();
    let files = files.map(|file| file.unwrap().file_name().into_string().unwrap());
    let there: Vec<_> = files.filter(|name| name.ends_with(".crt")).collect();
    assert!(there.len() >= 8, "{there:?}");
    for name in &there {
        let label = format!(r#"{{certificate="{}"}}"#, name.trim_end_matches(".crt"));
        assert!(numbers.contains(&label), "{name}");
    }
    fs::remove_file(folder.path().join("pki/peer.crt")).unwrap();
    let numbers = text(&load(folder.path()).await.numbers.part);
    let end = |name: &str| {
        let series = "cave_certificate_expiration_timestamp_seconds";
        value(&numbers, &format!(r#"{series}{{certificate="{name}"}}"#))
    };
    assert_eq!(end("admin"), Some(soon.unix_timestamp() as f64));
    let days = |name| (end(name).unwrap() - soon.unix_timestamp() as f64) / 86400.0;
    assert_eq!(days("etcd").round(), 362.0);
    assert_eq!(days("apiserver").round(), 362.0);
    assert_eq!(days("ca").round(), 3647.0);
    // What is not there has no end.
    assert_eq!(end("peer"), None);
}

#[tokio::test]
async fn a_node_that_is_alone_leads_and_has_no_raft() {
    let folder = TempDir::new().unwrap();
    new_cluster(folder.path());
    let numbers = text(&load(folder.path()).await.numbers.part);
    assert_eq!(value(&numbers, "etcd_server_has_leader"), Some(1.0));
    assert_eq!(value(&numbers, "etcd_server_is_leader"), Some(1.0));
    for name in ["cave_raft_", "etcd_server_proposals_", "etcd_network_"] {
        assert!(!numbers.contains(name), "{name}");
    }
}

#[tokio::test]
async fn who_does_not_hear_the_others_has_no_leader() {
    let folder = TempDir::new().unwrap();
    one_of_three(folder.path());
    let node = load(folder.path()).await;
    let peer = |numbers: &str, number| {
        let labels = format!(r#"Local="1",Remote="{number}""#);
        value(numbers, &format!("etcd_network_active_peers{{{labels}}}"))
    };
    let numbers = text(&node.numbers.part);
    assert_eq!(value(&numbers, "etcd_server_has_leader"), Some(0.0));
    assert_eq!(value(&numbers, "etcd_server_is_leader"), Some(0.0));
    assert_eq!(
        (peer(&numbers, 2), peer(&numbers, 3)),
        (Some(0.0), Some(0.0))
    );

    node.peer_registry.note_heartbeat(3);
    // The clock of the computer was ahead when node 2 was heard, and is set
    // back since then.
    node.peer_registry.heard_long_ago(2);
    let numbers = text(&node.numbers.part);
    assert_eq!(
        (peer(&numbers, 2), peer(&numbers, 3)),
        (Some(0.0), Some(1.0))
    );

    // The same one leads twice, and was gone in between. etcd counts both.
    let changes = "etcd_server_leader_changes_seen_total";
    let mut core = node.raft.core.lock().await;
    for (term, seen) in [(1, 1.0), (2, 1.0), (3, 2.0)] {
        if term == 2 {
            // The other one asks for votes, and nobody leads until it has them.
            let args = RequestVoteArgs {
                term,
                candidate_id: 3,
                last_log_index: 0,
                last_log_term: 0,
            };
            core.handle_request_vote(args, Instant::now()).unwrap();
            core.tick(Instant::now()).unwrap();
        } else {
            let args = AppendEntriesArgs {
                term,
                leader_id: 2,
                prev_log_index: 0,
                prev_log_term: 0,
                entries: vec![],
                leader_commit: 0,
            };
            core.handle_append_entries(args, Instant::now()).unwrap();
        }
        let numbers = text(&node.numbers.part);
        assert_eq!(value(&numbers, changes), Some(seen), "term {term}");
        let leads = f64::from(u8::from(term != 2));
        assert_eq!(value(&numbers, "etcd_server_has_leader"), Some(leads));
    }
    drop(core);

    // It asks for votes, in one term after the other.
    let mut core = node.raft.core.lock().await;
    for _ in 0..3 {
        let late = core.election_deadline();
        core.tick(late).unwrap();
    }
    let numbers = text(&node.numbers.part);
    assert_eq!(value(&numbers, "cave_raft_term"), Some(6.0));
    assert_eq!(value(&numbers, "etcd_server_has_leader"), Some(0.0));
}

#[tokio::test]
async fn a_proposal_is_pending_and_then_committed_or_failed() {
    let folder = TempDir::new().unwrap();
    let mut core = RaftCore::new_for_test(1, vec![1, 2, 3], folder.path(), Instant::now());
    let raft: Raft = core.numbers.clone();
    let mut registry = prometheus_client::registry::Registry::default();
    let peers = crate::raft_transport::PeerRegistry::new(1, "https://127.0.0.1:0".into());
    raft.register(&mut registry, Arc::new(peers));
    let of = |name: &str| value(&text(&registry), name).unwrap_or_else(|| panic!("no {name}"));

    let notifier = ApplyNotifier::new();
    let short = Duration::from_millis(20);
    // Who does not lead takes no proposal, so none has failed.
    let shared = Arc::new(Mutex::new(core));
    let refused = propose_and_wait(&shared, &notifier, RaftCommand::NoOp, short).await;
    assert!(matches!(refused, Err(WriteError::NotLeader { .. })));
    assert_eq!(of("etcd_server_proposals_failed_total"), 0.0);
    assert_eq!(of("etcd_server_leader_changes_seen_total"), 0.0);

    core = Arc::into_inner(shared).unwrap().into_inner();
    core.become_leader_for_test(Instant::now());
    assert_eq!(of("etcd_server_is_leader"), 1.0);
    assert_eq!(of("etcd_server_leader_changes_seen_total"), 1.0);
    let shared = Arc::new(Mutex::new(core));

    // Nobody else answers.
    let late = propose_and_wait(&shared, &notifier, RaftCommand::NoOp, short).await;
    assert!(matches!(late, Err(WriteError::Timeout { .. })));
    assert_eq!(of("etcd_server_proposals_failed_total"), 1.0);
    assert_eq!(of("cave_raft_commit_duration_seconds_count"), 0.0);

    let long = Duration::from_secs(20);
    let proposal = {
        let (shared, notifier) = (shared.clone(), notifier.clone());
        tokio::spawn(
            async move { propose_and_wait(&shared, &notifier, RaftCommand::NoOp, long).await },
        )
    };
    while of("etcd_server_proposals_pending") != 1.0 {
        tokio::task::yield_now().await;
    }
    notifier.publish(2);
    assert_eq!(proposal.await.unwrap().unwrap(), 2);
    assert_eq!(of("etcd_server_proposals_pending"), 0.0);
    assert_eq!(of("etcd_server_proposals_failed_total"), 1.0);
    assert_eq!(of("cave_raft_commit_duration_seconds_count"), 1.0);
    shared.lock().await.tick(Instant::now()).unwrap();
    assert_eq!(of("cave_raft_log_entries"), 2.0);

    // The leader cannot write it down: something is in the way of the draft.
    fs::create_dir(folder.path().join("raft/state.bin.tmp")).unwrap();
    let refused = propose_and_wait(&shared, &notifier, RaftCommand::NoOp, short).await;
    assert!(matches!(refused, Err(WriteError::NotLeader { .. })));
    assert_eq!(of("etcd_server_proposals_failed_total"), 2.0);
    assert_eq!(of("etcd_server_proposals_pending"), 0.0);
}

/// Raft does not write down how far the others agree. After a start this node
/// hears it from the leader; 0 would look like a store that has lost everything.
#[tokio::test]
async fn how_much_is_agreed_on_has_no_series_before_it_is_known() {
    const TOTALS: [&str; 2] = [
        "etcd_server_proposals_committed_total",
        "etcd_server_proposals_applied_total",
    ];
    let folder = TempDir::new().unwrap();
    one_of_three(folder.path());
    let append = |entries, leader_commit| AppendEntriesArgs {
        term: 1,
        leader_id: 2,
        prev_log_index: 0,
        prev_log_term: 0,
        entries,
        leader_commit,
    };
    let entry = LogEntry {
        term: 1,
        index: 1,
        command: serde_json::to_vec(&RaftCommand::NoOp).unwrap(),
    };
    {
        let node = load(folder.path()).await;
        let numbers = text(&node.numbers.part);
        // There is nothing yet.
        assert_eq!(TOTALS.map(|name| value(&numbers, name)), [Some(0.0); 2]);
        let mut core = node.raft.core.lock().await;
        let entries = vec![entry.clone()];
        core.handle_append_entries(append(entries, 1), Instant::now())
            .unwrap();
        core.tick(Instant::now()).unwrap();
        let numbers = text(&node.numbers.part);
        assert_eq!(value(&numbers, TOTALS[0]), Some(1.0));
    }
    let node = load(folder.path()).await;
    let numbers = text(&node.numbers.part);
    assert_eq!(value(&numbers, "cave_raft_log_entries"), Some(1.0));
    assert_eq!(TOTALS.map(|name| value(&numbers, name)), [None; 2]);
    let mut core = node.raft.core.lock().await;
    core.handle_append_entries(append(vec![entry], 1), Instant::now())
        .unwrap();
    core.tick(Instant::now()).unwrap();
    let numbers = text(&node.numbers.part);
    assert_eq!(value(&numbers, TOTALS[0]), Some(1.0));
}

/// It ends when the node cannot write down its vote. The node then hears the
/// others and asks for nothing itself.
#[tokio::test]
async fn whether_the_driver_of_raft_runs_is_a_number() {
    let folder = TempDir::new().unwrap();
    let long_ago = Instant::now().checked_sub(Duration::from_secs(30)).unwrap();
    let core = RaftCore::new_for_test(1, vec![1, 2, 3], folder.path(), long_ago);
    let raft: Raft = core.numbers.clone();
    let mut registry = prometheus_client::registry::Registry::default();
    let peers = crate::raft_transport::PeerRegistry::new(1, "https://127.0.0.1:0".into());
    let peers = Arc::new(peers);
    raft.register(&mut registry, peers.clone());
    let is_up = || value(&text(&registry), "cave_raft_driver_up");
    assert_eq!(is_up(), Some(0.0));
    let handle = RaftHandle {
        core: Arc::new(Mutex::new(core)),
        registry: peers,
    };
    let run = |handle| tokio::spawn(run_driver(handle, reqwest::Client::new()));

    let running = run(handle.clone());
    while is_up() != Some(1.0) {
        tokio::task::yield_now().await;
    }
    running.abort();
    assert!(running.await.unwrap_err().is_cancelled());
    assert_eq!(is_up(), Some(0.0));

    // Something is in the way of the draft.
    fs::create_dir_all(folder.path().join("raft/state.bin.tmp")).unwrap();
    let ended = tokio::time::timeout(Duration::from_secs(20), run(handle));
    assert!(ended.await.unwrap().unwrap().is_err());
    assert_eq!(is_up(), Some(0.0));
}
