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

const RUNS: usize = 1000;
const SEED: u64 = 711266;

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
    let log = EtcdLog::open(folder.path(), store.clone(), found, Log::default()).await;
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
    // Its value has the beginning of a longer one in it.
    let cut = "\x13\x02\0\0\0revision\x01\0\0\0\0\x02\0\0more";
    let cut = put(3, "part", cut);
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
        // Where something begins, and where the parts would end if they were whole.
        let (mut begins, mut would_end) = (Vec::new(), Vec::new());
        for revision in 1..=3 + any.below(20) as u64 {
            let key = format!("key/{}", any.below(6));
            let value = "v".repeat(any.below(40));
            let is_put = any.below(4) > 0;
            let record = match is_put {
                true => put(revision, &key, &value),
                false => delete(revision, &key),
            };
            begins.push(log.len());
            behind_a_part = !behind_a_part && any.below(4) == 0;
            if behind_a_part {
                would_end.push(log.len() + record.len());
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
        begins.push(log.len());
        log.extend(put(99, "last", "x"));
        begins.push(log.len());
        expected.insert("last".into(), "x".into());
        // One that lacks as many bytes as the next records have passes for whole.
        if would_end.iter().any(|end| begins.contains(end)) {
            continue;
        }
        let folder = a_folder(None, &log);
        let (store, found) = restore(folder.path()).await.unwrap();
        assert_eq!(values(&store), expected, "log {number}: {log:?}");
        assert_eq!(found.whole, log.len() as u64);
    }
}

/// A value can have any bytes, those of records too, as in a copy of a log.
#[tokio::test]
async fn a_value_with_records_in_it_is_a_value() {
    let copy = [put(7, "inside", "x"), delete(8, "k")].concat();
    let copy = String::from_utf8(copy).unwrap();
    let log = [put(1, "k", "x"), put(2, "copy", &copy), put(3, "last", "x")];
    let expected = these(&[("copy", &copy), ("k", "x"), ("last", "x")]);
    let folder = a_folder(None, &log.concat());
    a_start_has(&folder, &expected, "in the middle").await;
    let folder = a_folder(None, &log[..2].concat());
    let expected = these(&[("copy", &copy), ("k", "x")]);
    a_start_has(&folder, &expected, "at the end").await;
}

/// The same in a log of this program, when the last write was cut off: that of
/// such a value, or the one behind it. What it lacks can be there as zeros.
#[tokio::test]
async fn a_value_with_a_record_in_it_stays_one_when_the_log_is_cut_off() {
    // One whose checksum is text, as the value of a request over HTTP is.
    let newer = |n: u32| {
        let value = format!("inside {n}");
        let record = Record {
            op: PUT,
            revision: 9,
            key: b"k",
            value: value.as_bytes(),
            older: false,
            continues: false,
            lease: None,
        };
        record.encode()
    };
    let is_text = |record: &Vec<u8>| std::str::from_utf8(record).is_ok();
    let newer = (0..).map(newer).find(is_text).unwrap();
    for inside in [newer, put(9, "k", "inside")] {
        let copy = String::from_utf8([&inside, &b"and more"[..]].concat()).unwrap();
        let folder = a_folder(None, b"");
        let (store, log) = start(&folder).await;
        let mut ends = Vec::new();
        for (key, value) in [("k", "x"), ("copy", &copy), ("last", "x")] {
            change(&store, key, Some(value));
            log.is_kept().await.unwrap();
            ends.push(fs::read(folder.path().join("etcd/wal.log")).unwrap().len());
        }
        let written = fs::read(folder.path().join("etcd/wal.log")).unwrap();
        for end in ends[0]..=ends[2] {
            let mut expected = these(&[("k", "x"), ("copy", &copy), ("last", "x")]);
            expected.retain(|key, _| match key.as_str() {
                "copy" => end >= ends[1],
                "last" => end == ends[2],
                _ => true,
            });
            for zeros in [0, ends[1].saturating_sub(end), ends[2] - end] {
                let log = [&written[..end], &vec![0; zeros]].concat();
                let folder = a_folder(None, &log);
                let about = format!("cut off at {end}, then {zeros} zeros");
                a_start_has(&folder, &expected, &about).await;
            }
        }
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

/// The older program repeated old records at a start and gave them new numbers.
/// So its snapshot can have an old value with a high one.
#[tokio::test]
async fn an_old_value_that_came_back_does_not_come_back_again() {
    let mut log: Vec<Vec<u8>> = (2..=8).map(|n| put(n, "lease", &n.to_string())).collect();
    log.extend([put(9, "config", "one"), put(10, "old", "x")]);
    // The next run, from the numbers of the snapshot before it.
    log.extend([put(5, "config", "two"), delete(6, "old")]);
    let saved = snapshot(
        7,
        &[("lease", "8", 5), ("config", "one", 6), ("old", "x", 7)],
    );
    let folder = a_folder(Some(&saved), &log.concat());
    let expected = these(&[("config", "two"), ("lease", "8")]);
    a_start_has(&folder, &expected, "three runs").await;
    assert_eq!(kept(&folder, "snapshot.bin.kept"), [saved]);
}

/// Up to 71d266fd a change took its number before it waited for the log, so two
/// at once can stand there the other way round.
#[tokio::test]
async fn changes_that_overtake_each_other_are_of_one_run() {
    let quiet = [("q1", 2), ("q2", 4), ("q3", 3), ("q4", 5)];
    let burst = [("b1", 6), ("b2", 8), ("b3", 7)];
    let mut log: Vec<_> = quiet.iter().map(|(key, at)| put(*at, key, "x")).collect();
    log.extend(burst.iter().map(|(key, at)| put(*at, key, "first")));
    let mut saved: Vec<_> = quiet.iter().map(|(key, at)| (*key, "x", *at)).collect();
    saved.extend([("b1", "last", 9), ("b2", "last", 10), ("b3", "last", 11)]);
    let saved = snapshot(11, &saved);
    let folder = a_folder(Some(&saved), &log.concat());
    let last = ["b1", "b2", "b3"].map(|key| (key, "last"));
    let expected = these(&[&last[..], &quiet.map(|(key, _)| (key, "x"))].concat());
    a_start_has(&folder, &expected, "overtaken").await;
}

/// Keys that nobody changes keep their numbers over the runs, so the first run
/// agrees with every snapshot about them. All that the last one has written of
/// the changes in the snapshot is older.
#[tokio::test]
async fn quiet_keys_say_nothing_about_the_run() {
    let quiet: Vec<String> = (2..=40).map(|at| format!("quiet/{at:02}")).collect();
    let mut log: Vec<_> = quiet
        .iter()
        .zip(2..)
        .map(|(key, at)| put(at, key, "x"))
        .collect();
    let mut saved: Vec<_> = quiet
        .iter()
        .zip(2..)
        .map(|(key, at)| (&key[..], "x", at))
        .collect();
    let burst: Vec<String> = (0..20).map(|n| format!("burst/{n:02}")).collect();
    // The second run, which found nothing to change, and the third.
    log.push(put(40, "quiet/40", "x"));
    log.extend(burst.iter().zip(41..).map(|(key, at)| put(at, key, "1")));
    saved.extend(burst.iter().zip(90..).map(|(key, at)| (&key[..], "2", at)));
    let expected: Values = saved
        .iter()
        .map(|(k, v, _)| (k.to_string(), v.to_string()))
        .collect();
    let folder = a_folder(Some(&snapshot(120, &saved)), &log.concat());
    a_start_has(&folder, &expected, "quiet").await;
}

/// The first start is cut off at any place after it has begun to write into the
/// log and before its snapshot has its name.
#[tokio::test]
async fn a_first_start_that_is_cut_off_begins_again() {
    let log = [put(3, "k", "1"), put(5, "k", "2")].concat();
    let saved = snapshot(4, &[("a", "x", 2), ("k", "1", 3), ("b", "x", 4)]);
    let expected = these(&[("a", "x"), ("b", "x"), ("k", "2")]);
    wherever_it_is_cut_off(&log, &saved, &expected).await;
    // 4 deletes `gone`, and 5 is `b`. The start writes that in the other order.
    let log = [put(2, "a", "x"), put(3, "gone", "x"), put(6, "c", "x")].concat();
    let saved = snapshot(6, &[("a", "x", 2), ("b", "x", 5), ("c", "x", 6)]);
    let expected = these(&[("a", "x"), ("b", "x"), ("c", "x")]);
    wherever_it_is_cut_off(&log, &saved, &expected).await;
}

async fn wherever_it_is_cut_off(log: &[u8], saved: &[u8], expected: &Values) {
    let folder = a_folder(Some(saved), log);
    drop(start(&folder).await);
    let written = fs::read(folder.path().join("etcd/wal.log")).unwrap();
    assert!(written.len() > log.len());
    for end in log.len()..=written.len() {
        let folder = a_folder(Some(saved), &written[..end]);
        a_start_has(&folder, expected, &format!("cut off at {end}")).await;
    }
}

/// Somebody puts the snapshot from before the update back, and leaves the log
/// where it is. What has changed since is newer.
#[tokio::test]
async fn a_snapshot_from_before_the_update_takes_nothing_back() {
    // 3 is `k` = 2, which the older program lost.
    let log = [put(2, "k", "1"), put(4, "other", "x")].concat();
    let saved = snapshot(4, &[("k", "2", 3), ("other", "x", 4)]);
    let folder = a_folder(Some(&saved), &log);
    let (store, log) = start(&folder).await;
    assert_eq!(values(&store), these(&[("k", "2"), ("other", "x")]));
    change(&store, "k", Some("3"));
    log.is_kept().await.unwrap();
    fs::write(folder.path().join("etcd/snapshot.bin"), &saved).unwrap();
    let expected = these(&[("k", "3"), ("other", "x")]);
    a_start_has(&folder, &expected, "put back").await;
}

/// The keys with their values and their revisions.
type Numbered = BTreeMap<String, (String, u64)>;

/// The older program as it was: what it does at a start, and what it writes.
#[derive(Default)]
struct OlderProgram {
    /// The revision and the keys of its last snapshot, with their revisions.
    saved: Option<(u64, Numbered)>,
    log: Vec<(u8, u64, String, String)>,
    keys: Numbered,
    revision: u64,
    /// The last change of every key, whatever the program knows about it.
    changed: BTreeMap<String, Option<String>>,
}

impl OlderProgram {
    /// `restore_etcd_store`: puts every key again, and then all that has a
    /// higher number than the snapshot.
    fn start(&mut self) {
        (self.keys, self.revision) = (BTreeMap::new(), 1);
        let (revision, keys) = self.saved.clone().unwrap_or_default();
        let mut keys: Vec<_> = keys.into_iter().collect();
        keys.sort_by_key(|(_, (_, at))| *at);
        for (key, (value, _)) in keys {
            self.revision += 1;
            self.keys.insert(key, (value, self.revision));
        }
        for (op, at, key, value) in &self.log {
            if *at > revision {
                self.revision += 1;
                match *op {
                    PUT => self
                        .keys
                        .insert(key.clone(), (value.clone(), self.revision)),
                    _ => self.keys.remove(key),
                };
            }
        }
    }

    fn change(&mut self, key: String, value: Option<String>, is_logged: bool) {
        self.revision += 1;
        let op = match &value {
            Some(value) => {
                let kv = (value.clone(), self.revision);
                self.keys.insert(key.clone(), kv);
                PUT
            }
            // It takes a number, and nobody is told.
            None if self.keys.remove(&key).is_none() => return,
            None => DELETE,
        };
        self.changed.insert(key.clone(), value.clone());
        if is_logged {
            let value = value.unwrap_or_default();
            self.log.push((op, self.revision, key, value));
        }
    }

    fn snapshot(&mut self) {
        self.saved = Some((self.revision, self.keys.clone()));
    }

    /// Three to five runs that end by a signal, or by SIGKILL some time after
    /// the last snapshot. Of those that lose changes, `loses` out of eight are
    /// not in the log. Every change has a value of its own.
    fn some_runs(any: &mut Numbers, loses: usize, kills: bool) -> Self {
        let mut program = Self::default();
        let mut value = 0;
        let quiet = any.below(30);
        for run in 0..3 + any.below(3) {
            program.start();
            let first = program.log.len();
            for key in 0..if run == 0 { quiet } else { 0 } {
                program.change(format!("quiet/{key}"), Some("x".into()), true);
            }
            let changes = 1 + any.below(25);
            let by_a_signal = any.below(2) == 0 || !kills;
            let snapshot_after = any.below(2 * changes);
            for change in 0..changes {
                value += 1;
                let key = format!("key/{}", any.below(8));
                let new = (any.below(4) > 0).then(|| value.to_string());
                program.change(key, new, any.below(8) >= loses);
                if change == snapshot_after {
                    program.snapshot();
                }
            }
            if by_a_signal {
                program.snapshot();
            }
            // Two clients at once.
            for at in first + 1..program.log.len() {
                if any.below(8) == 0 && program.log[at - 1].2 != program.log[at].2 {
                    program.log.swap(at - 1, at);
                }
            }
        }
        program
    }

    async fn after_the_update(&self) -> Values {
        let log = self.log.iter();
        let log: Vec<u8> = log
            .flat_map(|(op, at, k, v)| older(*op, *at, k, v))
            .collect();
        let saved = self.saved.as_ref().map(|(revision, keys)| {
            let kvs = keys.iter().map(|(k, (v, at))| (&k[..], &v[..], *at));
            snapshot(*revision, &kvs.collect::<Vec<_>>())
        });
        let folder = a_folder(saved.as_deref(), &log);
        values(&restore(folder.path()).await.unwrap().0)
    }
}

#[tokio::test]
async fn a_whole_older_log_has_the_last_value_of_every_key() {
    let mut any = Numbers(SEED);
    for number in 0..RUNS {
        let program = OlderProgram::some_runs(&mut any, 0, true);
        let changed = program.changed.clone().into_iter();
        let expected: Values = changed.filter_map(|(k, v)| Some((k, v?))).collect();
        let found = program.after_the_update().await;
        let (saved, log) = (&program.saved, &program.log);
        assert_eq!(found, expected, "{number}: {saved:?}, {log:?}");
    }
}

/// How many keys are wrong, how many would be by the log alone, and how many of
/// the wrong ones are right in the log.
async fn after_changes_were_lost(kills: bool) -> [usize; 3] {
    let mut any = Numbers(SEED);
    let [mut wrong, mut by_log, mut worse] = [0; 3];
    for _ in 0..RUNS {
        let program = OlderProgram::some_runs(&mut any, 2, kills);
        let found = program.after_the_update().await;
        for (key, value) in &program.changed {
            let last = program.log.iter().rev().find(|(_, _, of, _)| of == key);
            let in_log = last.filter(|(op, ..)| *op == PUT).map(|(.., value)| value);
            let is_wrong = found.get(key) != value.as_ref();
            wrong += usize::from(is_wrong);
            by_log += usize::from(in_log != value.as_ref());
            worse += usize::from(is_wrong && in_log == value.as_ref());
        }
    }
    println!("kills {kills}: wrong {wrong}, by the log alone {by_log}, worse {worse}");
    [wrong, by_log, worse]
}

/// The log lacks a fourth of all changes. What the snapshot adds makes more
/// keys right, and none wrong.
#[tokio::test]
async fn where_an_older_log_is_right_it_stays_so() {
    let [wrong, by_log, worse] = after_changes_were_lost(false).await;
    assert_eq!(worse, 0);
    assert!(wrong * 2 < by_log, "{wrong} of {by_log}");
}

/// If a run was killed before its first snapshot, the next one forgot a part of
/// it. A value that only the snapshot has can be older than such a change, and
/// nothing says so.
#[tokio::test]
async fn after_a_kill_the_snapshot_still_makes_far_more_right_than_wrong() {
    let [wrong, by_log, worse] = after_changes_were_lost(true).await;
    assert!(worse * 30 < by_log - wrong, "{worse}, {wrong} of {by_log}");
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
                    let value = format!("{run}/{change}");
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

/// The same with a deletion, while no snapshot can be written. Nobody is told
/// that it is kept, not after the next change either, until there is one.
#[tokio::test]
async fn a_deletion_that_only_a_snapshot_has_waits_for_it() {
    let folder = a_folder(None, b"");
    let (store, log) = start(&folder).await;
    change(&store, "gone", Some("x"));
    log.is_kept().await.unwrap();
    // The draft of a snapshot has this name.
    let in_its_way = folder.path().join("etcd/snapshot.bin.tmp");
    fs::create_dir(&in_its_way).unwrap();
    change(&store, "gone", None);
    for n in 0..6000 {
        change(&store, &format!("{n:04}"), Some("x"));
    }
    store.compaction(&CompactionRequest {
        revision: store.current_revision(),
        physical: false,
    });
    assert!(log.is_kept().await.is_err());
    change(&store, "later", Some("x"));
    assert!(log.is_kept().await.is_err());
    fs::remove_dir(&in_its_way).unwrap();
    log.is_kept().await.unwrap();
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
