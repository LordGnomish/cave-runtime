// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! `Maintenance` and `Cluster`.

use super::*;
use cave_etcd::models::Member;

/// The numbers are those of etcd after the same requests.
#[tokio::test]
async fn the_hash_of_the_keys_is_the_one_of_etcd() {
    let server = Server::new();
    server.put("a", "1").await;
    server.put("b", "2").await;
    server.put("a", "3").await;
    server.delete("b", "").await;
    server.put("f", "x").await;
    let hash = |revision| {
        let mut client = server.maintenance();
        async move { client.hash_kv(pb::HashKvRequest { revision }).await }
    };
    let found = ok(hash(0).await);
    assert_eq!((found.hash, found.hash_revision), (1_207_042_745, 6));
    assert_eq!(found.compact_revision, -1);
    let found = ok(hash(5).await);
    assert_eq!((found.hash, found.hash_revision), (1_125_682_900, 5));
    ok(server.compact(5).await);
    let found = ok(hash(0).await);
    assert_eq!((found.hash, found.compact_revision), (3_993_636_313, 5));
    let compacted = "etcdserver: mvcc: required revision has been compacted";
    refused(hash(4).await, Code::OutOfRange, compacted);
    let future = "etcdserver: mvcc: required revision is a future revision";
    refused(hash(7).await, Code::OutOfRange, future);
}

/// What a compaction has left of a key counts until the key is written again
/// (`kvindex.Keep`). These numbers are those of etcd too.
#[tokio::test]
async fn what_was_written_again_is_not_in_the_hash() {
    let server = Server::new();
    server.put("a", "1").await;
    server.put("b", "2").await;
    server.put("a", "3").await;
    ok(server.compact(4).await);
    server.put("a", "4").await;
    server.delete("b", "").await;
    server.delete("a", "").await;
    server.put("c", "5").await;
    for (revision, expected) in [
        (5, 4_172_218_597),
        (6, 3_629_374_025),
        // There is no key at all, and then everything counts.
        (7, 3_034_030_581),
        (8, 3_661_133_194),
    ] {
        let ask = pb::HashKvRequest { revision };
        let found = ok(server.maintenance().hash_kv(ask).await);
        assert_eq!(found.hash, expected, "{revision}");
    }
}

/// A key that is deleted and put in one revision, which only a delete of all
/// keys from one on allows, does not count as one that is there.
#[tokio::test]
async fn what_was_replaced_in_a_revision_is_in_its_hash() {
    let server = Server::new();
    server.put("a", "1").await;
    server.put("b", "2").await;
    ok(server.compact(3).await);
    for (key, expected) in [("b", 1_824_816_574), ("a", 3_619_976_271)] {
        let delete = pb::DeleteRangeRequest {
            key: key.into(),
            range_end: vec![0],
            ..Default::default()
        };
        let replace = pb::TxnRequest {
            success: vec![
                op(Op::RequestDeleteRange(delete)),
                op(Op::RequestPut(put(key, "3"))),
            ],
            ..Default::default()
        };
        ok(server.kv().txn(replace).await);
        let ask = pb::HashKvRequest { revision: 0 };
        let found = ok(server.maintenance().hash_kv(ask).await);
        assert_eq!(found.hash, expected, "{key}");
    }
}

#[tokio::test]
async fn the_status_is_that_of_a_leader_of_one() {
    let server = Server::new();
    let empty = ok(server.maintenance().status(pb::StatusRequest {}).await);
    // `etcdctl endpoint status` divides by it.
    assert!(empty.db_size > 0 && empty.db_size_in_use > 0);
    server.put("a", vec![0; 5000]).await;
    let status = ok(server.maintenance().status(pb::StatusRequest {}).await);
    let own = status.header.unwrap().member_id;
    assert_eq!((status.leader, revision(&status.header)), (own, 2));
    // Kubernetes looks at the version to know what it can ask for.
    // It is the release in the manifest, which is the only place that names it.
    let release = status.version.strip_suffix("-cave").unwrap();
    let pin = format!("[upstream]\norg        = \"etcd-io\"\nrepo       = \"etcd\"\nversion    = \"v{release}\"\n");
    assert!(include_str!("../../parity.manifest.toml").contains(&pin));
    let (series, _) = release.rsplit_once('.').unwrap();
    assert_eq!(status.storage_version, format!("{series}.0"));
    assert!(status.db_size >= empty.db_size + 5000);
    assert!(status.db_size_in_use > 0 && status.raft_index > 0);
    assert_eq!(status.errors, [""; 0]);
    assert!(!status.is_learner);
}

#[tokio::test]
async fn the_members_are_those_of_the_cluster() {
    let server = Server::new();
    let member = |id: u64| Member {
        id,
        name: format!("node-{id}"),
        peer_urls: vec![format!("https://192.0.2.{id}:6443")],
        client_urls: vec![format!("https://192.0.2.{id}:2379")],
        is_learner: false,
    };
    server.store.set_members(vec![member(1), member(2)], 2);
    let list = pb::MemberListRequest { linearizable: true };
    let found = ok(server.cluster().member_list(list).await);
    assert_eq!(found.header.unwrap().member_id, 2);
    let ids: Vec<_> = found.members.iter().map(|member| member.id).collect();
    assert_eq!(ids, [1, 2]);
    assert_eq!(found.members[1].name, "node-2");
    assert_eq!(found.members[1].client_ur_ls, ["https://192.0.2.2:2379"]);
    assert_eq!(found.members[1].peer_ur_ls, ["https://192.0.2.2:6443"]);

    // Nobody hears that there is a member which there is not.
    let fixed = "cave-etcd: the members are those the cluster was made with";
    let add = pb::MemberAddRequest {
        peer_ur_ls: vec!["https://192.0.2.3:6443".into()],
        is_learner: true,
    };
    refused(
        server.cluster().member_add(add).await,
        Code::Unimplemented,
        fixed,
    );
    let remove = pb::MemberRemoveRequest { id: 1 };
    refused(
        server.cluster().member_remove(remove).await,
        Code::Unimplemented,
        fixed,
    );
    assert_eq!(server.store.member_list().members.len(), 2);
}

#[tokio::test]
async fn alarms_are_set_listed_and_taken_back() {
    use pb::alarm_request::AlarmAction::{Activate, Deactivate, Get};
    let server = Server::new();
    let ask = |action: pb::alarm_request::AlarmAction, alarm: pb::AlarmType| {
        let mut client = server.maintenance();
        let req = pb::AlarmRequest {
            action: action.into(),
            member_id: 1,
            alarm: alarm.into(),
        };
        async move { ok(client.alarm(req).await).alarms }
    };
    let set = pb::AlarmMember {
        member_id: 1,
        alarm: pb::AlarmType::Nospace.into(),
    };
    assert_eq!(ask(Activate, pb::AlarmType::Nospace).await, [set]);
    assert_eq!(ask(Get, pb::AlarmType::None).await, [set]);
    assert_eq!(ask(Get, pb::AlarmType::Corrupt).await, []);
    let status = ok(server.maintenance().status(pb::StatusRequest {}).await);
    assert_eq!(status.errors, ["memberID:1 alarm:NOSPACE "]);
    ask(Deactivate, pb::AlarmType::Nospace).await;
    assert_eq!(ask(Get, pb::AlarmType::None).await, []);
}

/// `etcdctl snapshot save` keeps the parts as they come, and `etcdutl` takes a
/// file for one with a checksum by its length.
#[tokio::test]
async fn a_snapshot_comes_with_its_checksum() {
    let server = Server::new();
    for n in 0..40 {
        server.put(format!("k{n}"), vec![b'v'; 3000]).await;
    }
    let stream = server.maintenance().snapshot(pb::SnapshotRequest {}).await;
    let mut stream = ok(stream);
    let mut parts = Vec::new();
    let status = ok(server.maintenance().status(pb::StatusRequest {}).await);
    while let Some(part) = stream.message().await.unwrap() {
        assert!(part.blob.len() <= 32 * 1024);
        assert_eq!(part.version, status.storage_version);
        parts.push(part);
    }
    let sum = parts.pop().unwrap();
    assert_eq!((sum.blob.len(), sum.remaining_bytes), (32, 0));
    let file: Vec<u8> = parts.iter().flat_map(|part| part.blob.clone()).collect();
    assert_eq!(file.len() % 4096, 0);
    let first = &parts[0];
    assert_eq!(
        first.remaining_bytes as usize + first.blob.len(),
        file.len()
    );
    use sha2::{Digest, Sha256};
    assert_eq!(Sha256::digest(&file).as_slice(), sum.blob);
}
