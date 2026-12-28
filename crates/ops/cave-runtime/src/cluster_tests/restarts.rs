// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What is in etcd is there after a restart. Every run here ends right after
//! the last answer, like after `kill -9`; some write a snapshot before that, as
//! the end by a signal does.

use super::*;
use crate::cluster_runtime::persist_etcd_snapshot;
use crate::raft_command::RaftCommand;
use cave_etcd::models::PutRequest;
use serde_json::json;
use tokio::runtime::Runtime;

/// The etcd of a cluster that runs, asked by its administrator.
struct Etcd {
    running: Running,
    client: Client,
}

impl Etcd {
    async fn ask(&self, path: &str, body: Value) -> Value {
        let url = self.running.etcd(&format!("/api/etcd/v3/{path}"));
        let answer = send(&self.client, Method::POST, &url, &body).await;
        let (code, body) = answer.unwrap();
        assert_eq!(code, 200, "{path}: {body}");
        body
    }

    async fn put(&self, key: &str, value: &str) {
        self.ask("kv/put", json!({"key": b64(key), "value": b64(value)}))
            .await;
    }

    async fn delete(&self, key: &str, end: &str) {
        self.ask(
            "kv/deleterange",
            json!({"key": b64(key), "range_end": b64(end)}),
        )
        .await;
    }

    /// Every key with its value and its revisions, and the revision of the
    /// store.
    async fn everything(&self) -> Value {
        let all = json!({"key": b64("\0"), "range_end": b64("\0")});
        self.ask("kv/range", all).await
    }

    /// The keys with their values.
    async fn values(&self) -> Vec<(String, String)> {
        let everything = self.everything().await;
        let text = |value: &Value| {
            let bytes: Vec<u8> = serde_json::from_value(value.clone()).unwrap();
            let bytes = cave_etcd::b64::decode(std::str::from_utf8(&bytes).unwrap());
            String::from_utf8(bytes).unwrap()
        };
        let kvs = everything["kvs"].as_array().unwrap().iter();
        kvs.map(|kv| (text(&kv["key"]), text(&kv["value"])))
            .collect()
    }

    /// The snapshots that are written every minute and at the end.
    async fn snapshot(&self) {
        self.running.runtime.shutdown_persist().await.unwrap();
    }
}

fn b64(text: &str) -> String {
    cave_etcd::b64::encode(text.as_bytes())
}

fn pairs(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    let owned = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string()));
    owned.collect()
}

fn a_cluster() -> TempDir {
    let folder = TempDir::new().unwrap();
    new_cluster(folder.path());
    folder
}

/// One run of the cluster in `folder`. When `work` is done nothing else is: all
/// its tasks are gone.
fn run<T>(folder: TempDir, work: impl AsyncFnOnce(&Etcd) -> T) -> (TempDir, T) {
    let runtime = Runtime::new().unwrap();
    let done = runtime.block_on(async {
        let running = Running::on(folder).await;
        let client = running.administrator();
        let etcd = Etcd { running, client };
        let result = work(&etcd).await;
        (etcd.running.folder, result)
    });
    drop(runtime);
    done
}

// ── Three restarts ───────────────────────────────────────────────────────────

/// Writes a key ten times in every run and does `change`, with every order of
/// runs that end with a snapshot and of runs that do not.
fn after_a_restart_it_is_as_before(change: impl AsyncFn(&Etcd, usize)) {
    for ends in 0..8 {
        let mut folder = a_cluster();
        let mut before = Value::Null;
        for number in 0..4 {
            let with_a_snapshot = ends & (1 << number) != 0;
            (folder, before) = run(folder, async |etcd| {
                if number > 0 {
                    let after = etcd.everything().await;
                    assert_eq!(after, before, "runs {ends:03b}, before run {number}");
                }
                for n in 0..10 {
                    etcd.put("k", &format!("{number}/{n}")).await;
                }
                change(etcd, number).await;
                let before = etcd.everything().await;
                if with_a_snapshot {
                    etcd.snapshot().await;
                }
                before
            });
        }
    }
}

#[test]
fn a_key_that_is_written_again() {
    after_a_restart_it_is_as_before(async |_, _| {});
}

#[test]
fn keys_that_come_and_go() {
    after_a_restart_it_is_as_before(async |etcd, run| {
        etcd.put(&format!("new/{run}"), "x").await;
        if run > 0 {
            etcd.delete(&format!("new/{}", run - 1), "").await;
        }
    });
}

#[test]
fn several_keys_in_one_request() {
    after_a_restart_it_is_as_before(async |etcd, run| {
        for key in ["many/1", "many/2", "many/3", "other"] {
            etcd.put(key, &run.to_string()).await;
        }
        etcd.delete("many/", "many0").await;
        let put = |key| json!({"Put": {"key": b64(key), "value": b64("x"), "prev_kv": false}});
        let both = json!({"compare": [], "success": [put("one"), put("two")], "failure": []});
        etcd.ask("kv/txn", both).await;
    });
}

/// It changes nothing and takes no revision, before and after a restart.
#[test]
fn a_request_that_finds_no_key() {
    after_a_restart_it_is_as_before(async |etcd, _| etcd.delete("nobody", "").await);
}

#[test]
fn a_lease_that_ends() {
    after_a_restart_it_is_as_before(async |etcd, run| {
        let lease = etcd.ask("lease/grant", json!({"TTL": 600})).await["ID"].clone();
        for key in ["leased/1", "leased/2"] {
            let value = b64(&run.to_string());
            let put = json!({"key": b64(key), "value": value, "lease": lease});
            etcd.ask("kv/put", put).await;
        }
        etcd.ask("lease/revoke", json!({ "ID": lease })).await;
    });
}

#[test]
fn a_compaction() {
    after_a_restart_it_is_as_before(async |etcd, _| {
        let revision = etcd.everything().await["header"]["revision"].clone();
        let compact = json!({"revision": revision, "physical": false});
        etcd.ask("kv/compaction", compact).await;
        etcd.put("behind it", "x").await;
    });
}

/// A snapshot is written while the cluster runs, and more is changed behind it.
#[test]
fn what_changes_behind_a_snapshot_is_there_too() {
    let (folder, before) = run(a_cluster(), async |etcd| {
        for n in 0..10 {
            etcd.put("k", &n.to_string()).await;
        }
        etcd.put("gone", "x").await;
        etcd.snapshot().await;
        etcd.put("k", "last").await;
        etcd.delete("gone", "").await;
        etcd.everything().await
    });
    let (folder, ()) = run(folder, async |etcd| {
        assert_eq!(etcd.everything().await, before);
        etcd.snapshot().await;
    });
    run(folder, async |etcd| {
        assert_eq!(etcd.everything().await, before);
        assert_eq!(etcd.values().await, pairs(&[("k", "last")]));
    });
}

/// More changes in one moment than anybody could write down one by one.
#[test]
fn many_changes_at_once_are_all_there() {
    const MANY: usize = 6000;
    let (folder, before) = run(a_cluster(), async |etcd| {
        for n in 0..MANY {
            etcd.running.runtime.etcd_store.put(&PutRequest {
                key: format!("{n:04}"),
                value: n.to_string(),
                lease: None,
                prev_kv: false,
            });
        }
        etcd.put("last", "x").await;
        etcd.everything().await
    });
    run(folder, async |etcd| {
        let after = etcd.everything().await;
        assert_eq!(after["count"], MANY + 1);
        assert_eq!(after, before);
    });
}

/// The power can go in the middle of a write.
#[test]
fn a_part_of_a_record_hides_nothing_that_comes_later() {
    let mut folder = a_cluster();
    for (number, part) in [&[40, 0][..], &[40, 0, 0, 0, 0, 9], &[0; 11]]
        .iter()
        .enumerate()
    {
        (folder, _) = run(folder, async |etcd| {
            etcd.put(&format!("{number}"), "x").await;
        });
        let log = folder.path().join("etcd/wal.log");
        let mut log = fs::OpenOptions::new().append(true).open(log).unwrap();
        std::io::Write::write_all(&mut log, part).unwrap();
    }
    let expected = pairs(&[("0", "x"), ("1", "x"), ("2", "x")]);
    for _ in 0..2 {
        (folder, _) = run(folder, async |etcd| {
            assert_eq!(etcd.values().await, expected);
        });
    }
}

// ── One node of several ──────────────────────────────────────────────────────

/// Node 1 of three, whose leader is this test.
struct Follows<'a> {
    etcd: &'a Etcd,
    leader: Client,
}

impl<'a> Follows<'a> {
    fn of(etcd: &'a Etcd) -> Self {
        let authority = etcd.running.authority();
        let two = authority.certificate("system:cave-peer:2", &["system:cave-peers"], |_| {});
        let leader = etcd.running.client(Some(&two));
        Self { etcd, leader }
    }

    /// Entries behind the first `prev`, all of them kept, from a leader in `term`.
    async fn gets(&self, term: u64, prev: u64, commands: &[RaftCommand]) {
        let entry = |(index, command): (u64, &RaftCommand)| {
            let command = command.encode().unwrap();
            json!({ "term": 1, "index": index, "command": command })
        };
        let entries: Vec<Value> = (prev + 1..).zip(commands).map(entry).collect();
        let body = json!({
            "type": "AppendEntries", "term": term, "leader_id": 2, "prev_log_index": prev,
            "prev_log_term": u64::from(prev > 0), "leader_commit": prev + entries.len() as u64,
            "entries": entries,
        });
        let url = self.etcd.running.api("/raft/rpc");
        let answer = send(&self.leader, Method::POST, &url, &body).await;
        let (code, answer) = answer.unwrap();
        assert_eq!((code, &answer["success"]), (200, &json!(true)), "{answer}");
        // They are carried out a moment later, and on the disk after that.
        let all = prev + commands.len() as u64;
        let store = &self.etcd.running.runtime.etcd_store;
        for _ in 0..400 {
            if store.carried_out().index == all && store.is_kept() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the changes are not carried out");
    }
}

fn put(key: &str, value: &str) -> RaftCommand {
    RaftCommand::EtcdPut {
        key: key.into(),
        value: value.into(),
        lease: None,
    }
}

fn one_of_three() -> TempDir {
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
    folder
}

/// A node that starts again goes on behind the last change that it has carried
/// out. No key has an older value again, nobody who watches hears of a change
/// twice, and the revisions stay those of the other nodes.
#[test]
fn a_node_of_several_carries_a_change_out_once() {
    let first = [
        put("k", "1"),
        put("gone", "x"),
        put("k", "2"),
        RaftCommand::EtcdDelete {
            key: "gone".into(),
            range_end: None,
        },
    ];
    for with_a_snapshot in [false, true] {
        // A node stands for election while it hears nobody, so each leader has a
        // term far behind the one before.
        let (folder, before) = run(one_of_three(), async |etcd| {
            Follows::of(etcd).gets(1_000, 0, &first).await;
            if with_a_snapshot {
                etcd.snapshot().await;
            }
            etcd.everything().await
        });
        assert_eq!(before["header"]["revision"], 5);
        let (folder, last) = run(folder, async |etcd| {
            assert_eq!(etcd.everything().await, before);
            let mut watch = etcd.running.runtime.etcd_store.subscribe();
            Follows::of(etcd).gets(2_000, 4, &[put("k", "3")]).await;
            let heard = watch.try_recv().unwrap();
            assert_eq!((heard.kv.mod_revision, &heard.kv.value[..]), (6, &b"3"[..]));
            assert!(watch.try_recv().is_err(), "a change is heard of twice");
            assert_eq!(etcd.values().await, pairs(&[("k", "3")]));
            etcd.everything().await
        });
        run(folder, async |etcd| {
            assert_eq!(etcd.everything().await, last);
        });
    }
}

/// The nodes begin a new log with the etcd of one of them, as the runbook says
/// for a control plane that has lost its state. Every change of that log is new.
#[test]
fn with_a_new_log_every_change_is_carried_out() {
    let (folder, ()) = run(one_of_three(), async |etcd| {
        let first = [put("a", "1"), put("b", "1"), put("c", "1")];
        Follows::of(etcd).gets(1_000, 0, &first).await;
    });
    fs::remove_file(folder.path().join("raft/state.bin")).unwrap();
    let mut folder = folder;
    for (term, prev, changes, expected) in [
        (
            1_000,
            0,
            &[put("a", "2")][..],
            [("a", "2"), ("b", "1"), ("c", "1")],
        ),
        (
            2_000,
            1,
            &[put("b", "2"), put("c", "2")],
            [("a", "2"), ("b", "2"), ("c", "2")],
        ),
    ] {
        (folder, _) = run(folder, async |etcd| {
            Follows::of(etcd).gets(term, prev, changes).await;
            assert_eq!(etcd.values().await, pairs(&expected));
        });
    }
}

// ── The files ────────────────────────────────────────────────────────────────

/// The snapshot of every minute and the one at the end can fall together.
#[tokio::test(flavor = "multi_thread")]
async fn two_snapshots_do_not_take_each_others_files() {
    let folder = TempDir::new().unwrap();
    let store = std::sync::Arc::new(cave_etcd::store::KvStore::new());
    let mut all = tokio::task::JoinSet::new();
    for _ in 0..64 {
        let (folder, store) = (folder.path().to_owned(), store.clone());
        all.spawn(async move { persist_etcd_snapshot(&folder, &store).await });
    }
    while let Some(written) = all.join_next().await {
        written.unwrap().unwrap();
    }
    let files = fs::read_dir(folder.path().join("etcd")).unwrap();
    let files: Vec<_> = files.map(|file| file.unwrap().file_name()).collect();
    assert_eq!(files, ["snapshot.bin"]);
}

/// Written by cave-runtime at 7bf67745, asked over HTTPS on port 2379. First
/// run: `k` ten times, `gone`, three keys that go in one request, one that ends
/// with its lease; SIGTERM. Second run: `k` = new, `extra`, `gone` deleted;
/// SIGKILL. The third run did not have the changes of the second any more. It
/// wrote `later`; SIGTERM.
fn a_cluster_from_before() -> TempDir {
    a_cluster_with("etcd_before_marks")
}

/// A new cluster with the etcd that an older version has written.
fn a_cluster_with(files: &str) -> TempDir {
    let folder = a_cluster();
    let etcd = folder.path().join("etcd");
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let fixtures = fixtures.join(files);
    for (from, to) in [("snapshot.bin", "snapshot.bin"), ("wal.bin", "wal.log")] {
        fs::copy(fixtures.join(from), etcd.join(to)).unwrap();
    }
    folder
}

/// The log of the program from before has every change in its order, whatever
/// the snapshot says.
#[test]
fn a_cluster_from_before_has_the_last_value_of_every_key() {
    let expected = [("extra", "x"), ("k", "new"), ("later", "x")];
    let (mut folder, before) = run(a_cluster_from_before(), async |etcd| {
        assert_eq!(etcd.values().await, pairs(&expected));
        etcd.put("k", "newer").await;
        etcd.everything().await
    });
    for with_a_snapshot in [false, true, false] {
        (folder, _) = run(folder, async |etcd| {
            assert_eq!(etcd.everything().await, before);
            if with_a_snapshot {
                etcd.snapshot().await;
            }
        });
    }
}

/// It is one log, over all programs that have written to it. One from before
/// that cannot read the snapshot has every change in it, too.
#[test]
fn the_log_of_a_cluster_from_before_goes_on() {
    let folder = a_cluster_from_before();
    let log = folder.path().join("etcd/wal.log");
    let before = fs::read(&log).unwrap();
    let (folder, ()) = run(folder, async |etcd| etcd.put("k", "newer").await);
    assert!(fs::read(&log).unwrap().starts_with(&before));
    let files = fs::read_dir(folder.path().join("etcd")).unwrap();
    let mut files: Vec<_> = files.map(|file| file.unwrap().file_name()).collect();
    files.sort();
    // The snapshot of the program from before had an older value of `k`.
    let expected = ["snapshot.bin", "snapshot.bin.kept-1", "wal.log"];
    assert_eq!(files, expected);
}

/// A record as the program from before wrote it (38e79b0c).
fn old_record(op: u8, revision: u64, key: &str, value: &str) -> Vec<u8> {
    let length = |bytes: usize| (bytes as u32).to_le_bytes();
    let mut record = length(17 + key.len() + value.len()).to_vec();
    record.push(op);
    record.extend(revision.to_le_bytes());
    record.extend([length(key.len()), length(value.len())].concat());
    record.extend([key, value].concat().bytes());
    record
}

/// The disk was full for a while: the log has a part of a record in its middle
/// and lacks what came next. The snapshot has all of it.
#[test]
fn a_cluster_from_before_whose_disk_was_full_has_what_it_had() {
    let log = [
        old_record(0, 1, "k", "before it"),
        old_record(0, 2, "gone", "x"),
        old_record(0, 3, "other", "old"),
        old_record(0, 4, "other", "new")[..25].to_vec(),
        // 5 was a request that found nothing to delete, 6 is `k`.
        old_record(1, 7, "gone", ""),
        old_record(0, 8, "new", "x"),
    ];
    let store = cave_etcd::store::KvStore::new();
    for (key, value, revision) in [
        ("other", "new", 4),
        ("k", "a day later", 6),
        ("new", "x", 8),
    ] {
        store.restore_put(key.as_bytes(), value.as_bytes(), revision);
    }
    let folder = a_cluster();
    let etcd = folder.path().join("etcd");
    fs::create_dir_all(&etcd).unwrap();
    let snapshot = cave_etcd::snap_db::save_from_store(&store, 0);
    fs::write(etcd.join("snapshot.bin"), snapshot).unwrap();
    fs::write(etcd.join("wal.log"), log.concat()).unwrap();
    let expected = pairs(&[("k", "a day later"), ("new", "x"), ("other", "new")]);
    let (folder, ()) = run(folder, async |etcd| {
        assert_eq!(etcd.values().await, expected);
    });
    fs::remove_file(etcd.join("snapshot.bin")).unwrap();
    run(folder, async |etcd| {
        assert_eq!(etcd.values().await, expected);
    });
}

/// Without the snapshot, whatever happened to it, every change comes from the
/// logs: from the one until now, too.
#[test]
fn without_a_snapshot_the_logs_have_everything() {
    let (mut folder, _) = run(a_cluster_from_before(), async |etcd| {
        etcd.put("k", "newer").await;
        etcd.snapshot().await;
        etcd.delete("extra", "").await;
    });
    let expected = pairs(&[("k", "newer"), ("later", "x")]);
    for _ in 0..2 {
        fs::remove_file(folder.path().join("etcd/snapshot.bin")).unwrap();
        (folder, _) = run(folder, async |etcd| {
            assert_eq!(etcd.values().await, expected);
        });
    }
}

/// Written by cave-runtime at 10806b84, asked with etcdctl. What one request has
/// changed is several records of one revision there. First run: puts, a
/// transaction, the deletion of `many/`, `leased` with a lease; SIGTERM. Second
/// run: the same of `many/`, a transaction that deletes `two`, one that deletes
/// everything from `b` on and puts `c` again, `last`; SIGKILL.
#[test]
fn a_cluster_with_the_records_of_a_revision_one_by_one() {
    let expected = [("a", "first"), ("c", "second"), ("last", "x")];
    for with_the_snapshot in [true, false] {
        let mut folder = a_cluster_with("etcd_before_whole_revisions");
        if !with_the_snapshot {
            fs::remove_file(folder.path().join("etcd/snapshot.bin")).unwrap();
        }
        for _ in 0..2 {
            (folder, _) = run(folder, async |etcd| {
                assert_eq!(etcd.values().await, pairs(&expected));
                if with_the_snapshot {
                    let everything = etcd.everything().await;
                    let revisions = everything["kvs"].as_array().unwrap().iter();
                    let revisions = revisions.map(|kv| kv["mod_revision"].as_u64().unwrap());
                    assert_eq!(revisions.collect::<Vec<_>>(), [4, 18, 19]);
                }
            });
        }
    }
}

/// The leases with their keys, and the hash of all keys, as etcd's clients see
/// them.
async fn leases(cluster: &Running) -> (Vec<(i64, i64, Vec<Vec<u8>>)>, u32) {
    let mut client = etcd_clients::client(cluster, &cluster.certificate_of("admin")).await;
    let mut leases = Vec::new();
    for lease in client.leases().await.unwrap().leases() {
        let options = etcd_client::LeaseTimeToLiveOptions::new().with_keys();
        let lease = client.lease_time_to_live(lease.id(), Some(options)).await;
        let lease = lease.unwrap();
        let mut keys = lease.keys().to_vec();
        keys.sort();
        leases.push((lease.id(), lease.granted_ttl(), keys));
    }
    leases.sort();
    let hash = client.hash_kv(0).await.unwrap().hash();
    (leases, hash)
}

/// The leases are there after a restart, whichever way the run ended, and go on.
#[test]
fn a_lease_ends_after_a_restart_too() {
    for with_a_snapshot in [false, true] {
        let (folder, before) = run(a_cluster(), async |etcd| {
            let admin = etcd.running.certificate_of("admin");
            let mut client = etcd_clients::client(&etcd.running, &admin).await;
            let long = client.lease_grant(600, None).await.unwrap().id();
            let short = client.lease_grant(3, None).await.unwrap().id();
            let gone = client.lease_grant(600, None).await.unwrap().id();
            for (key, lease) in [("long/1", long), ("long/2", long), ("lock", short)] {
                let options = etcd_client::PutOptions::new().with_lease(lease);
                client.put(key, "x", Some(options)).await.unwrap();
            }
            if with_a_snapshot {
                etcd.snapshot().await;
            }
            client.lease_revoke(gone).await.unwrap();
            client.put("long/2", "without it", None).await.unwrap();
            let (leases, hash) = leases(&etcd.running).await;
            assert_eq!(leases.len(), 2);
            (leases, hash, etcd.everything().await)
        });
        run(folder, async |etcd| {
            let (leases, hash) = leases(&etcd.running).await;
            assert_eq!((leases, etcd.everything().await), (before.0, before.2));
            // It is about the older revisions too, which a snapshot does not have.
            assert_eq!(hash == before.1, !with_a_snapshot);
            let keys = async || {
                let values = etcd.values().await;
                values.into_iter().map(|(key, _)| key).collect::<Vec<_>>()
            };
            let start = std::time::Instant::now();
            while keys().await != ["long/1", "long/2"] {
                assert!(start.elapsed() < Duration::from_secs(20));
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        });
    }
}

/// The power goes while the last request is written: a start has all that it has
/// changed, or nothing.
#[test]
fn a_transaction_is_there_as_a_whole_or_not_at_all() {
    let (folder, (before, begin)) = run(a_cluster(), async |etcd| {
        etcd.put("k", "before").await;
        let length = fs::metadata(etcd.running.folder.path().join("etcd/wal.log"));
        let before = etcd.everything().await;
        let put = |key: &str| json!({"Put": {"key": b64(key), "value": b64("after")}});
        let txn = json!({"success": [put("k"), put("one"), put("two")]});
        etcd.ask("kv/txn", txn).await;
        (before, length.unwrap().len() as usize)
    });
    let file = folder.path().join("etcd/wal.log");
    let log = fs::read(&file).unwrap();
    let mut folder = folder;
    for length in [begin + 1, begin + 40, log.len() - 40, log.len() - 1] {
        fs::write(&file, &log[..length]).unwrap();
        (folder, _) = run(folder, async |etcd| {
            assert_eq!(etcd.everything().await, before, "{length}");
        });
    }
    fs::write(&file, &log).unwrap();
    run(folder, async |etcd| {
        let all = [("k", "after"), ("one", "after"), ("two", "after")];
        assert_eq!(etcd.values().await, pairs(&all));
    });
}

/// Users and roles are saved like keys: they are there after a `kill -9` right
/// behind the answer, and so is whether signing in is on.
#[test]
fn users_and_roles_are_there_after_a_restart() {
    let (folder, ()) = run(a_cluster(), async |etcd| {
        let admin = etcd.running.certificate_of("admin");
        let mut client = etcd_clients::client(&etcd.running, &admin).await;
        client.role_add("reader").await.unwrap();
        let read = etcd_client::Permission::read("public/").with_prefix();
        client.role_grant_permission("reader", read).await.unwrap();
        client.user_add("ann", "ann's", None).await.unwrap();
        client.user_grant_role("ann", "reader").await.unwrap();
    });
    let (folder, ()) = run(folder, async |etcd| {
        let admin = etcd.running.certificate_of("admin");
        let mut client = etcd_clients::client(&etcd.running, &admin).await;
        let ann = client.user_get("ann").await.unwrap();
        assert_eq!(ann.roles(), ["reader"]);
        let reader = client.role_get("reader").await.unwrap();
        assert_eq!(reader.permissions().len(), 1);
        client.user_add("root", "root's", None).await.unwrap();
        client.user_grant_role("root", "root").await.unwrap();
        client.auth_enable().await.unwrap();
    });
    run(folder, async |etcd| {
        assert!(etcd.running.runtime.etcd_store.auth_is_enabled());
    });
}
