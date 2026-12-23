// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! `SqliteStore` on a real database file, driven through the public API.
//!
//! The round trips and the missing rows of the in-memory store are in
//! `test_gap_close_edges.rs`. This file states what depends on the SQLite
//! library underneath and is not stated there: which values survive a
//! reopening, the order of rows with the same time, and the text of the
//! errors, which reaches the caller as `HermesError::Memory`. A change after
//! an update of `rusqlite` or of the SQLite it bundles shows up as a failing
//! test.

use cave_hermes::memory::{MemoryProvider, MemoryRecord, SqliteStore};
use tempfile::tempdir;

fn record(id: &str, scope: &str, body: &str, created_at: &str) -> MemoryRecord {
    MemoryRecord {
        id: id.into(),
        scope: scope.into(),
        body: body.into(),
        created_at: created_at.into(),
    }
}

#[test]
fn records_come_back_as_written_after_reopening() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("hermes.db");
    let t = "2026-05-19T12:00:00Z";
    // The empty text must stay a text (the columns are NOT NULL), and U+0000
    // must not end a value.
    let records = [
        record("plain", "s", "hello", t),
        record("empty", "", "", ""),
        record("nul", "s", "before\0after", t),
        record("wide", "s", "αβγ 漢字 \u{1F600}", t),
        record("00123", "s", "1e3", t),
        record("it's", "s", "\"quoted\"; -- text", t),
    ];
    {
        let store = SqliteStore::open(&path).unwrap();
        for r in &records {
            store.put(r.clone()).unwrap();
        }
    }
    let store = SqliteStore::open(&path).unwrap();
    assert_eq!(store.len().unwrap(), records.len());
    for r in &records {
        assert_eq!(store.get(&r.id).unwrap().as_ref(), Some(r));
    }
    assert_eq!(store.list_scope("").unwrap(), [records[1].clone()]);
}

#[test]
fn a_scope_is_ordered_by_time_and_then_by_first_write() {
    let store = SqliteStore::in_memory().unwrap();
    let (early, late) = ("2026-05-19T12:00:00Z", "2026-05-19T12:00:01Z");
    for (id, time) in [("m", late), ("z", early), ("a", late), ("k", early)] {
        store.put(record(id, "s", "1", time)).unwrap();
        store
            .put(record(&format!("other-{id}"), "t", "1", time))
            .unwrap();
    }
    // Replacing a record does not move it.
    store.put(record("z", "s", "2", early)).unwrap();
    let ids: Vec<String> = store
        .list_scope("s")
        .unwrap()
        .into_iter()
        .map(|r| r.id)
        .collect();
    assert_eq!(ids, ["z", "k", "m", "a"]);
}

#[test]
fn a_missing_table_is_an_error_that_names_the_table() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("hermes.db");
    let store = SqliteStore::open(&path).unwrap();
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch("DROP TABLE hermes_memory")
        .unwrap();
    let err = store.len().unwrap_err().to_string();
    assert!(
        err.ends_with("sqlite: no such table: hermes_memory"),
        "{err}"
    );
}

#[test]
fn a_value_that_is_not_text_is_an_error_and_not_a_record() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("hermes.db");
    let store = SqliteStore::open(&path).unwrap();
    store.put(record("k", "s", "v", "t")).unwrap();
    let conn = rusqlite::Connection::open(&path).unwrap();

    conn.execute("UPDATE hermes_memory SET body = x'0102'", [])
        .unwrap();
    let err = store.get("k").unwrap_err().to_string();
    assert!(
        err.ends_with("sqlite: Invalid column type Blob at index: 2, name: body"),
        "{err}"
    );

    // Text whose octets are not UTF-8.
    conn.execute("UPDATE hermes_memory SET body = CAST(x'61ff' AS TEXT)", [])
        .unwrap();
    for err in [
        store.get("k").unwrap_err(),
        store.list_scope("s").unwrap_err(),
    ] {
        let err = err.to_string();
        assert!(
            err.contains("invalid utf-8 sequence of 1 bytes from index 1"),
            "{err}"
        );
    }
}

#[test]
fn a_file_that_is_not_a_database_is_refused() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("notes.txt");
    std::fs::write(
        &path,
        "plain text, longer than the header of a database\n".repeat(20),
    )
    .unwrap();
    let err = SqliteStore::open(&path).err().expect("must be refused");
    let err = err.to_string();
    assert!(err.ends_with("sqlite: file is not a database"), "{err}");
}

#[test]
fn a_path_that_is_a_directory_is_refused_with_the_path() {
    let dir = tempdir().unwrap();
    let err = SqliteStore::open(dir.path())
        .err()
        .expect("must be refused");
    let err = err.to_string();
    let expected = format!(
        "sqlite: unable to open database file: {}",
        dir.path().display()
    );
    assert!(err.ends_with(&expected), "{err}");
}
