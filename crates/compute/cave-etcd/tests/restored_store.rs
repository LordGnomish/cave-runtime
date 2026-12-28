// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! A store that is put back from a snapshot is as it was when that was made:
//! the same keys with the same revisions, and the next change comes after the
//! last one, as in etcd (`server/storage/mvcc/kvstore.go`, `restore`).

use cave_etcd::auth::Caller;
use cave_etcd::cindex::ConsistentEntry;
use cave_etcd::error::EtcdError;
use cave_etcd::models::{
    AuthRoleAddRequest, AuthRoleDeleteRequest, DeleteRangeRequest, KeyValue, PutRequest,
    RangeRequest,
};
use cave_etcd::snap_db::{restore_into_store, save_from_store};
use cave_etcd::store::KvStore;
use std::sync::{mpsc, Arc};
use std::time::Duration;

fn put(store: &KvStore, key: &str, value: &str) -> u64 {
    let request = PutRequest {
        key: key.into(),
        value: value.into(),
        lease: None,
        prev_kv: false,
    };
    store.put(&request).header.revision
}

fn delete(store: &KvStore, key: &str, end: Option<&str>) -> u64 {
    let request = DeleteRangeRequest {
        key: key.into(),
        range_end: end.map(str::to_owned),
        prev_kv: false,
    };
    store.delete_range(&request).header.revision
}

/// Every key there is, at `revision` or now.
fn everything(store: &KvStore, revision: Option<u64>) -> Result<Vec<KeyValue>, EtcdError> {
    let request = RangeRequest {
        key: "\0".into(),
        range_end: Some("\0".into()),
        limit: None,
        revision,
        keys_only: false,
        count_only: false,
    };
    Ok(store.range(&request)?.kvs)
}

/// What a key says about itself, the lease aside: leases are not saved.
fn said(kvs: Vec<KeyValue>) -> Vec<(String, String, [u64; 3])> {
    let text = |bytes: Vec<u8>| String::from_utf8(bytes).unwrap();
    let said = kvs.into_iter().map(|kv| {
        let numbers = [kv.create_revision, kv.mod_revision, kv.version];
        (text(kv.key), text(kv.value), numbers)
    });
    said.collect()
}

fn restarted(store: &KvStore) -> KvStore {
    let (restored, header) = restore_into_store(&save_from_store(store, 0)).unwrap();
    assert_eq!(header.revision, store.current_revision());
    restored
}

/// A store with changes that are not in it any more: a key that was written
/// ten times, and some that are gone.
fn used() -> KvStore {
    let store = KvStore::new();
    for n in 0..10 {
        put(&store, "k", &n.to_string());
    }
    for key in ["a", "b/1", "b/2", "b/3"] {
        put(&store, key, "x");
    }
    delete(&store, "b/", Some("b0"));
    put(&store, "a", "y");
    store
}

#[test]
fn the_keys_have_the_revisions_they_had() {
    let store = used();
    let restored = restarted(&store);
    let expected = said(everything(&store, None).unwrap());
    assert_eq!(expected[1], ("k".into(), "9".into(), [2, 11, 10]));
    assert_eq!(said(everything(&restored, None).unwrap()), expected);
}

#[test]
fn the_next_change_comes_after_the_last_one() {
    let store = used();
    let last = store.current_revision();
    let restored = restarted(&store);
    assert_eq!(restored.current_revision(), last);
    assert_eq!(put(&restored, "k", "later"), last + 1);
    let again = restarted(&restored);
    assert_eq!(again.current_revision(), last + 1);
    let kvs = said(everything(&again, None).unwrap());
    assert_eq!(kvs[1], ("k".into(), "later".into(), [2, last + 1, 11]));
}

/// What was before the snapshot is not in it. Whoever asks for it is told so,
/// like after a compaction, and does not get another answer than before.
#[test]
fn what_is_older_than_the_snapshot_is_compacted() {
    let store = used();
    let last = store.current_revision();
    let restored = restarted(&store);
    let now = said(everything(&restored, Some(last)).unwrap());
    assert_eq!(now, said(everything(&store, Some(last)).unwrap()));
    let before = everything(&restored, Some(last - 1));
    let compacted = |error: &EtcdError| matches!(error, EtcdError::RevisionCompacted { .. });
    assert!(before.is_err_and(|error| compacted(&error)));
}

/// The last key there can be is `\u{10ffff}`.
#[test]
fn a_snapshot_has_every_key() {
    let store = KvStore::new();
    let keys = ["\0", "a", "\u{ffff}", "\u{1f600}", "\u{10ffff}/b"];
    for key in keys {
        put(&store, key, "x");
    }
    let restored = said(everything(&restarted(&store), None).unwrap());
    let restored: Vec<&str> = restored.iter().map(|(key, ..)| key.as_str()).collect();
    assert_eq!(restored, keys);
}

/// Somebody writes while the snapshot is made. It has what there was at its
/// revision and nothing else: here every revision after the first one is a key.
#[test]
fn a_snapshot_is_of_one_moment() {
    let store = KvStore::new();
    std::thread::scope(|scope| {
        let writer = scope.spawn(|| {
            for n in 0..20_000 {
                put(&store, &format!("{n:05}"), "x");
            }
        });
        while !writer.is_finished() {
            let (restored, header) = restore_into_store(&save_from_store(&store, 0)).unwrap();
            let keys = everything(&restored, None).unwrap().len() as u64;
            assert_eq!(keys + 1, header.revision);
        }
    });
}

/// The same at a node of several, where every change is from an entry of Raft.
#[test]
fn a_snapshot_says_which_entry_of_raft_its_revision_is_from() {
    let store = KvStore::new();
    let request = PutRequest {
        key: "k".into(),
        value: "x".into(),
        lease: None,
        prev_kv: false,
    };
    std::thread::scope(|scope| {
        let changes = scope.spawn(|| {
            for index in 1..=20_000 {
                let writer = store.writer();
                writer.put(&request);
                writer.has_carried_out(ConsistentEntry { index, term: 1 });
            }
        });
        while !changes.is_finished() {
            let (restored, header) = restore_into_store(&save_from_store(&store, 0)).unwrap();
            assert_eq!(restored.carried_out().index + 1, header.revision);
        }
    });
}

/// Somebody writes, somebody else changes the roles, and snapshots are made.
/// Each of them has the users or the keys to themselves for a moment, and nobody
/// may wait for somebody who waits for them.
#[test]
fn a_snapshot_holds_up_nobody_for_ever() {
    let store = Arc::new(KvStore::new());
    for n in 0..200 {
        put(&store, &format!("{n:03}"), "x");
    }
    let others: [fn(&KvStore); 2] = [
        |store| {
            let request = PutRequest {
                key: "k".into(),
                value: "x".into(),
                lease: None,
                prev_kv: false,
            };
            let written = store.write_as(&Caller::Server, |_| Ok(()), |w| Ok(w.put(&request)));
            written.unwrap();
        },
        |store| {
            let (name, role) = ("a role".to_owned(), "a role".to_owned());
            store.role_add(&AuthRoleAddRequest { name }).unwrap();
            store.role_delete(&AuthRoleDeleteRequest { role }).unwrap();
        },
    ];
    for other in others {
        let store = Arc::downgrade(&store);
        std::thread::spawn(move || {
            while let Some(store) = store.upgrade() {
                other(&store);
            }
        });
    }
    let (made, snapshots) = mpsc::channel();
    std::thread::spawn(move || {
        for _ in 0..200 {
            made.send(save_from_store(&store, 0).len()).unwrap();
        }
    });
    for n in 0..200 {
        let snapshot = snapshots.recv_timeout(Duration::from_secs(60));
        snapshot.unwrap_or_else(|_| panic!("they wait for each other after {n} snapshots"));
    }
}
