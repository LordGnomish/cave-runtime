// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The first start with the files of a program from before there were marks,
//! and what a start keeps of what it does not take over. The logs are written
//! here byte by byte as that program (38e79b0c, `wal::encode_record`) did.

use super::*;
use cave_etcd::models::{CompactionRequest, DeleteRangeRequest, PutRequest, RangeRequest};
use cave_etcd::snap_db::save_from_store;
use std::collections::BTreeMap;
use std::fs;
use tempfile::TempDir;

fn older(op: u8, revision: u64, key: &str, value: &str) -> Vec<u8> {
    let (key, value) = (key.as_bytes(), value.as_bytes());
    let mut record = Vec::new();
    record.extend((17 + key.len() as u32 + value.len() as u32).to_le_bytes());
    record.push(op);
    record.extend(revision.to_le_bytes());
    record.extend((key.len() as u32).to_le_bytes());
    record.extend((value.len() as u32).to_le_bytes());
    record.extend(key);
    record.extend(value);
    record
}

fn put(revision: u64, key: &str, value: &str) -> Vec<u8> {
    older(PUT, revision, key, value)
}

fn delete(revision: u64, key: &str) -> Vec<u8> {
    older(DELETE, revision, key, "")
}

/// A snapshot of `kvs` with their revisions, made at `revision`.
fn snapshot(revision: u64, kvs: &[(&str, &str, u64)]) -> Vec<u8> {
    let store = KvStore::new();
    for (key, value, at) in kvs {
        store.restore_put(key.as_bytes(), value.as_bytes(), *at);
    }
    store.continue_after(revision);
    save_from_store(&store, 0)
}

fn a_folder(saved: Option<&[u8]>, log: &[u8]) -> TempDir {
    let folder = TempDir::new().unwrap();
    let files = Files::of(folder.path());
    fs::create_dir(&files.folder).unwrap();
    if let Some(saved) = saved {
        fs::write(files.snapshot(), saved).unwrap();
    }
    fs::write(files.log(), log).unwrap();
    folder
}

type Values = BTreeMap<String, String>;

fn values(store: &KvStore) -> Values {
    let all = RangeRequest {
        key: "\0".into(),
        range_end: Some("\0".into()),
        limit: None,
        revision: None,
        keys_only: false,
        count_only: false,
    };
    let text = |bytes: Vec<u8>| String::from_utf8(bytes).unwrap();
    let kvs = store.range(&all).unwrap().kvs.into_iter();
    kvs.map(|kv| (text(kv.key), text(kv.value))).collect()
}

fn these(kvs: &[(&str, &str)]) -> Values {
    let owned = kvs.iter().map(|(k, v)| (k.to_string(), v.to_string()));
    owned.collect()
}

async fn start(folder: &TempDir) -> (Arc<KvStore>, EtcdLog) {
    let (store, found) = restore(folder.path()).await.unwrap();
    let log = EtcdLog::open(folder.path(), store.clone(), found).await;
    (store, log.unwrap())
}

/// The files in the folder of etcd whose name begins with `name`.
fn kept(folder: &TempDir, name: &str) -> Vec<Vec<u8>> {
    let files = fs::read_dir(folder.path().join("etcd")).unwrap();
    let mut files: Vec<_> = files.map(|file| file.unwrap().path()).collect();
    files.retain(|file| {
        file.file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with(name)
    });
    files.sort();
    files.iter().map(|file| fs::read(file).unwrap()).collect()
}

/// The first start has `expected`, and so have those after it: with the
/// snapshot, and with the log alone.
async fn a_start_has(folder: &TempDir, expected: &Values, about: &str) {
    for next in ["first", "second", "without a snapshot"] {
        if next == "without a snapshot" {
            fs::remove_file(folder.path().join("etcd/snapshot.bin")).unwrap();
        }
        let (store, log) = start(folder).await;
        assert_eq!(&values(&store), expected, "{about}, {next}");
        log.is_kept().await.unwrap();
    }
}

fn change(store: &KvStore, key: &str, value: Option<&str>) {
    let (key, prev_kv) = (key.to_owned(), false);
    match value {
        Some(value) => {
            let (value, lease) = (value.to_owned(), None);
            store.put(&PutRequest {
                key,
                value,
                lease,
                prev_kv,
            });
        }
        None => {
            store.delete_range(&DeleteRangeRequest {
                key,
                range_end: None,
                prev_kv,
            });
        }
    }
}

// ── A part of a record in the middle ─────────────────────────────────────────

/// The disk was full or the power went, and the older program went on writing
/// behind a part of a record. Its snapshot is of a day later.
#[tokio::test]
async fn a_part_of_a_record_in_an_older_log_hides_nothing_behind_it() {
    let before = [put(1, "k", "before it"), put(2, "gone", "x")].concat();
    let cut = put(3, "part", "of a record");
    let later = [
        put(3, "k", "a day later"),
        delete(4, "gone"),
        put(5, "new", "x"),
    ];
    let saved = snapshot(5, &[("k", "a day later", 3), ("new", "x", 5)]);
    let expected = these(&[("k", "a day later"), ("new", "x")]);
    for place in 1..cut.len() {
        let log = [&before, &cut[..place], &later.concat()].concat();
        let folder = a_folder(Some(&saved), &log);
        a_start_has(&folder, &expected, &format!("cut at {place}")).await;
        let folder = a_folder(None, &log);
        a_start_has(&folder, &expected, &format!("cut at {place}, no snapshot")).await;
    }
}

/// Numbers that look random and are the same in every run (xorshift).
struct Numbers(u64);

impl Numbers {
    fn below(&mut self, end: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % end as u64) as usize
    }
}

#[tokio::test]
async fn any_older_log_with_parts_of_records_is_read_to_its_end() {
    let mut any = Numbers(20_261_223);
    for number in 0..4000 {
        let (mut log, mut expected) = (Vec::new(), Values::new());
        let mut behind_a_part = false;
        for revision in 1..=3 + any.below(20) as u64 {
            let key = format!("key/{}", any.below(6));
            let value = "v".repeat(any.below(40));
            let is_put = any.below(4) > 0;
            let record = match is_put {
                true => put(revision, &key, &value),
                false => delete(revision, &key),
            };
            behind_a_part = !behind_a_part && any.below(4) == 0;
            if behind_a_part {
                log.extend(&record[..1 + any.below(record.len() - 1)]);
                continue;
            }
            log.extend(record);
            match is_put {
                true => expected.insert(key, value),
                false => expected.remove(&key),
            };
        }
        // Behind the last part there is a whole record.
        log.extend(put(99, "last", "x"));
        expected.insert("last".into(), "x".into());
        let folder = a_folder(None, &log);
        let (store, found) = restore(folder.path()).await.unwrap();
        assert_eq!(values(&store), expected, "log {number}: {log:?}");
        assert_eq!(found.whole, log.len() as u64);
    }
}

/// One bit of the length of a record is wrong. That record is lost, and none
/// of those behind it.
#[tokio::test]
async fn a_damaged_length_hides_no_other_record() {
    let folder = a_folder(None, b"");
    let (store, log) = start(&folder).await;
    for (key, value) in [("a", "first"), ("k", "damaged"), ("b", "x")] {
        change(&store, key, Some(value));
    }
    change(&store, "a", Some("last"));
    log.is_kept().await.unwrap();
    let whole = fs::read(folder.path().join("etcd/wal.log")).unwrap();
    let saved = fs::read(folder.path().join("etcd/snapshot.bin")).unwrap();
    let place = whole.windows(7).position(|at| at == b"damaged").unwrap();
    // The length, the kind, the revision, two lengths and the key.
    let place = place - 4 - 1 - 8 - 4 - 4 - 1;
    for bit in 0..32 {
        let mut log = whole.clone();
        log[place + bit / 8] ^= 1 << (bit % 8);
        let folder = a_folder(Some(&saved), &log);
        let (store, _log) = start(&folder).await;
        let mut found = values(&store);
        found.remove("k");
        assert_eq!(found, these(&[("a", "last"), ("b", "x")]), "bit {bit}");
    }
}

/// Nobody can read what stands behind the last whole record, but it may be all
/// that there is of a change.
#[tokio::test]
async fn what_a_start_cuts_off_is_kept() {
    let whole = put(1, "k", "x");
    let end = &put(2, "last", "a value")[..30];
    let folder = a_folder(None, &[&whole, end].concat());
    drop(start(&folder).await);
    assert_eq!(kept(&folder, "wal.log.cut"), [end]);
    let log = fs::read(folder.path().join("etcd/wal.log")).unwrap();
    assert!(log.starts_with(&whole));
    // Another one is another file, and the same one is there once.
    for _ in 0..2 {
        let file = folder.path().join("etcd/wal.log");
        let mut log = fs::read(&file).unwrap();
        log.extend([7; 9]);
        fs::write(&file, log).unwrap();
        drop(start(&folder).await);
    }
    assert_eq!(kept(&folder, "wal.log.cut"), [end, &[7; 9]]);
}

// ── Changes that the older log does not have ─────────────────────────────────

/// More changes were waiting than the older program could hold. Its log lacks
/// some, and its snapshot has them.
#[tokio::test]
async fn what_an_older_log_lacks_comes_from_the_snapshot() {
    let log = [
        put(1, "changed", "old"),
        put(2, "back", "1"),
        put(3, "back", "2"),
        put(4, "deleted", "x"),
        // 5 is `changed` = new, 6 is `back` = 1, 7 deletes `deleted` and 8 is
        // `never` = x.
        put(9, "logged", "x"),
        // Behind the snapshot.
        put(11, "later", "x"),
        delete(12, "logged"),
    ];
    let saved = snapshot(
        10,
        &[
            ("changed", "new", 5),
            ("back", "1", 6),
            ("never", "x", 8),
            ("logged", "x", 9),
        ],
    );
    let folder = a_folder(Some(&saved), &log.concat());
    let expected = these(&[
        ("changed", "new"),
        ("back", "1"),
        ("never", "x"),
        ("later", "x"),
    ]);
    a_start_has(&folder, &expected, "a gap").await;
    assert_eq!(kept(&folder, "snapshot.bin.kept"), [saved]);
}

/// What has changed behind the snapshot counts, also for a key that the log had
/// lost a change of before.
#[tokio::test]
async fn what_the_log_has_behind_the_snapshot_comes_last() {
    let log = [
        put(1, "k", "old"),
        // 2 is `k` = lost.
        put(3, "other", "x"),
        put(5, "k", "last"),
        // The next run of the program.
        put(3, "again", "x"),
    ];
    let saved = snapshot(4, &[("k", "lost", 2), ("other", "x", 3)]);
    let folder = a_folder(Some(&saved), &log.concat());
    let expected = these(&[("again", "x"), ("k", "last"), ("other", "x")]);
    a_start_has(&folder, &expected, "behind the snapshot").await;
}

/// Nothing says where in the log the snapshot was made. A value that only the
/// snapshot has stays, and the log has the last word on the others.
#[tokio::test]
async fn a_value_that_only_the_snapshot_has_stays() {
    let log = [
        put(7, "k", "old"),
        put(8, "other", "1"),
        put(9, "other", "2"),
    ];
    let saved = snapshot(9, &[("k", "new", 1), ("other", "1", 2)]);
    let folder = a_folder(Some(&saved), &log.concat());
    let expected = these(&[("k", "new"), ("other", "2")]);
    a_start_has(&folder, &expected, "nowhere").await;
    assert_eq!(kept(&folder, "snapshot.bin.kept"), [saved]);
}

/// Two runs of the older program. The second one loses changes on the way to its
/// log until it writes its last snapshot, and ends by SIGKILL some time later.
#[tokio::test]
async fn whatever_an_older_log_lacks_every_key_has_its_last_value() {
    let mut any = Numbers(38_790);
    for number in 0..500 {
        let mut now = BTreeMap::<String, (String, u64)>::new();
        let mut log = Vec::new();
        let mut deletions_lost = Vec::new();
        let mut saved = Vec::new();
        for run in 0..2 {
            // It counts the keys that it finds, in the order of their changes.
            let mut keys: Vec<_> = now.values_mut().collect();
            keys.sort_by_key(|(_, at)| *at);
            let mut revision = keys.len() as u64;
            keys.into_iter().zip(1..).for_each(|((_, at), n)| *at = n);
            let changes = 5 + any.below(30);
            let snapshot_after = any.below(changes);
            let mut losing = false;
            for change in 0..changes {
                revision += 1;
                let key = format!("key/{}", any.below(8));
                // The first change is written, because nothing waits yet, and the
                // last ones before the snapshot, because the newest ones stay.
                losing = run == 1 && change > 0 && change + 2 <= snapshot_after && {
                    losing ^ (any.below(4) == 0)
                };
                if any.below(4) > 0 || !now.contains_key(&key) {
                    let value = any.below(4).to_string();
                    if !losing {
                        log.extend(put(revision, &key, &value));
                    }
                    now.insert(key, (value, revision));
                } else {
                    match losing {
                        true => deletions_lost.push(key.clone()),
                        false => log.extend(delete(revision, &key)),
                    }
                    now.remove(&key);
                }
                if change == snapshot_after {
                    let kvs = now.iter().map(|(k, (v, at))| (&k[..], &v[..], *at));
                    saved = snapshot(revision, &kvs.collect::<Vec<_>>());
                }
            }
        }
        let folder = a_folder(Some(&saved), &log);
        let (store, _log) = start(&folder).await;
        let mut found = values(&store);
        // Such a key can be back.
        found.retain(|key, _| now.contains_key(key) || !deletions_lost.contains(key));
        let now: Values = now.into_iter().map(|(k, (v, _))| (k, v)).collect();
        assert_eq!(found, now, "log {number}");
    }
}

/// Somebody has taken the log away. The new one gets every key.
#[tokio::test]
async fn a_snapshot_without_a_log_is_enough() {
    let saved = snapshot(9, &[("k", "x", 4), ("other", "x", 7)]);
    let folder = a_folder(Some(&saved), b"");
    fs::remove_file(folder.path().join("etcd/wal.log")).unwrap();
    let expected = these(&[("k", "x"), ("other", "x")]);
    a_start_has(&folder, &expected, "no log").await;
}

/// Nothing is kept of a snapshot that has nothing else than the log.
#[tokio::test]
async fn a_snapshot_that_the_log_agrees_with_is_not_kept() {
    let log = [put(1, "k", "x"), put(2, "other", "x")].concat();
    let saved = snapshot(2, &[("k", "x", 1), ("other", "x", 2)]);
    let folder = a_folder(Some(&saved), &log);
    drop(start(&folder).await);
    assert_eq!(kept(&folder, "snapshot.bin").len(), 1);
}

// ── The log has every change ─────────────────────────────────────────────────

/// More changes at once than the channel holds, and no snapshot afterwards.
#[tokio::test]
async fn a_log_has_all_of_many_changes_at_once() {
    let folder = a_folder(None, b"");
    let (store, log) = start(&folder).await;
    change(&store, "gone", Some("x"));
    log.is_kept().await.unwrap();
    change(&store, "gone", None);
    for n in 0..6000 {
        change(&store, &format!("{n:04}"), Some("x"));
    }
    log.is_kept().await.unwrap();
    fs::remove_file(folder.path().join("etcd/snapshot.bin")).unwrap();
    let (restored, _) = restore(folder.path()).await.unwrap();
    assert_eq!(values(&restored).len(), 6000);
    assert_eq!(values(&restored), values(&store));
}

/// The same, and what has changed first is compacted before it is written.
#[tokio::test]
async fn a_compaction_takes_no_change_out_of_the_log() {
    let folder = a_folder(None, b"");
    let (store, log) = start(&folder).await;
    for n in 0..6000 {
        change(&store, &format!("{n:04}"), Some("x"));
    }
    store.compaction(&CompactionRequest {
        revision: 5000,
        physical: false,
    });
    log.is_kept().await.unwrap();
    fs::remove_file(folder.path().join("etcd/snapshot.bin")).unwrap();
    let (restored, _) = restore(folder.path()).await.unwrap();
    assert_eq!(values(&restored), values(&store));
}

/// Somebody empties the log to get space back while the program runs.
#[tokio::test]
async fn a_log_that_somebody_empties_goes_on() {
    let folder = a_folder(None, b"");
    let (store, log) = start(&folder).await;
    change(&store, "before", Some("x"));
    log.is_kept().await.unwrap();
    let file = folder.path().join("etcd/wal.log");
    fs::write(&file, b"").unwrap();
    let mut expected = these(&[("before", "x")]);
    for n in 0..3 {
        change(&store, &format!("after/{n}"), Some("x"));
        log.is_kept().await.unwrap();
        expected.insert(format!("after/{n}"), "x".into());
    }
    assert_ne!(fs::read(&file).unwrap()[..4], [0; 4]);
    a_start_has(&folder, &expected, "emptied").await;
}
