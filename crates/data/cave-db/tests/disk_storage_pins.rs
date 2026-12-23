// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! `DiskStorage` on a real database file, driven through the public API.
//!
//! What a caller sees here depends on the SQLite library underneath: which
//! rows come back and in which order, which error a missing table or a file
//! of another kind gives, how long a write waits for another writer. Each
//! test states one of these with fixed values, so a change after an update of
//! `rusqlite` or of the SQLite it bundles shows up as a failing test.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use cave_db::{DiskStorage, Filter, FilterOp, Storage, StorageError};
use rusqlite::ErrorCode;

/// A directory of its own for one test, removed when the test ends.
struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("cave_db_disk_{}_{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The SQLite error inside `err`; anything else fails the test.
fn sqlite_error(err: StorageError) -> rusqlite::Error {
    match err {
        StorageError::Sqlite(e) => e,
        other => panic!("expected a SQLite error, got {other:?}"),
    }
}

/// `created_at` and `updated_at` of one row, read past the public API.
fn times(path: &Path, id: &str) -> (String, String) {
    rusqlite::Connection::open(path)
        .unwrap()
        .query_row(
            "SELECT created_at, updated_at FROM kv WHERE id = ?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap()
}

#[tokio::test]
async fn values_come_back_as_written_after_reopening() {
    let dir = TestDir::new();
    let path = dir.file("kv.db");
    // The empty text must stay a text (the column is NOT NULL), and U+0000
    // must not end a value.
    let values = [
        ("json", r#"{"name":"alpha","n":1}"#),
        ("empty", ""),
        ("nul", "before\0after"),
        ("wide", "αβγ 漢字 \u{1F600}"),
        ("digits", "00123"),
        ("quote", "it's \"quoted\"; -- text"),
    ];
    {
        let store = DiskStorage::new(&path).unwrap();
        for (id, data) in values {
            store.put_raw("c", id, data).await.unwrap();
        }
    }
    let store = DiskStorage::new(&path).unwrap();
    for (id, data) in values {
        assert_eq!(
            store.get_raw("c", id).await.unwrap().as_deref(),
            Some(data),
            "{id}"
        );
    }
}

#[tokio::test]
async fn a_missing_row_is_none_or_false_and_not_an_error() {
    let dir = TestDir::new();
    let store = DiskStorage::new(dir.file("kv.db")).unwrap();
    store.put_raw("c", "a", "1").await.unwrap();
    assert_eq!(store.get_raw("c", "b").await.unwrap(), None);
    assert_eq!(store.get_raw("other", "a").await.unwrap(), None);
    assert!(store.list_raw("other").await.unwrap().is_empty());
    assert!(!store.delete("c", "b").await.unwrap());
    assert!(store.delete("c", "a").await.unwrap());
    assert!(!store.delete("c", "a").await.unwrap());
}

#[tokio::test]
async fn a_second_put_replaces_the_value_and_keeps_created_at() {
    let dir = TestDir::new();
    let path = dir.file("kv.db");
    let store = DiskStorage::new(&path).unwrap();
    store.put_raw("c", "a", "1").await.unwrap();
    let old = "2001-02-03 04:05:06";
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute("UPDATE kv SET created_at = ?1, updated_at = ?1", [old])
        .unwrap();

    store.put_raw("c", "a", "2").await.unwrap();

    assert_eq!(store.list_raw("c").await.unwrap(), ["2"]);
    let (created, updated) = times(&path, "a");
    assert_eq!(created, old);
    // The form of `datetime('now')`: "YYYY-MM-DD HH:MM:SS".
    assert_ne!(updated, old);
    assert_eq!(updated.len(), 19, "{updated}");
    assert_eq!(&updated[10..11], " ", "{updated}");
}

#[tokio::test]
async fn a_list_is_in_the_order_the_rows_were_first_written() {
    let dir = TestDir::new();
    let store = DiskStorage::new(dir.file("kv.db")).unwrap();
    for id in ["m", "z", "a", "k"] {
        store.put_raw("c", id, &format!("{id}1")).await.unwrap();
        store.put_raw("other", id, "x").await.unwrap();
    }
    store.put_raw("c", "z", "z2").await.unwrap();
    assert_eq!(store.list_raw("c").await.unwrap(), ["m1", "z2", "a1", "k1"]);
}

#[tokio::test]
async fn a_query_filters_the_rows_of_one_collection() {
    let dir = TestDir::new();
    let store = DiskStorage::new(dir.file("kv.db")).unwrap();
    let (one, two) = (r#"{"kind":"x","n":1}"#, r#"{"kind":"y","n":2}"#);
    store.put_raw("c", "1", one).await.unwrap();
    store.put_raw("c", "2", two).await.unwrap();
    store.put_raw("other", "3", one).await.unwrap();
    let filter = Filter {
        field: "kind".into(),
        op: FilterOp::Eq,
        value: "x".into(),
    };
    assert_eq!(store.query_raw("c", &filter).await.unwrap(), [one]);
}

#[tokio::test]
async fn a_missing_table_is_an_error_that_names_the_table() {
    let dir = TestDir::new();
    let path = dir.file("kv.db");
    let store = DiskStorage::new(&path).unwrap();
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch("DROP TABLE kv")
        .unwrap();
    let err = store.get_raw("c", "a").await.unwrap_err();
    assert_eq!(err.to_string(), "SQLite error: no such table: kv");
}

#[tokio::test]
async fn a_value_that_is_not_text_is_an_error_and_not_a_value() {
    let dir = TestDir::new();
    let path = dir.file("kv.db");
    let store = DiskStorage::new(&path).unwrap();
    store.put_raw("c", "a", "1").await.unwrap();
    let conn = rusqlite::Connection::open(&path).unwrap();

    conn.execute("UPDATE kv SET data = x'0102'", []).unwrap();
    let err = sqlite_error(store.get_raw("c", "a").await.unwrap_err());
    assert_eq!(
        err.to_string(),
        "Invalid column type Blob at index: 0, name: data"
    );

    // Text whose octets are not UTF-8.
    conn.execute("UPDATE kv SET data = CAST(x'61ff' AS TEXT)", [])
        .unwrap();
    for err in [
        store.get_raw("c", "a").await.unwrap_err(),
        store.list_raw("c").await.unwrap_err(),
    ] {
        let text = sqlite_error(err).to_string();
        assert!(
            text.contains("invalid utf-8 sequence of 1 bytes from index 1"),
            "{text}"
        );
    }
}

#[test]
fn a_file_that_is_not_a_database_is_refused() {
    let dir = TestDir::new();
    let path = dir.file("notes.txt");
    std::fs::write(
        &path,
        "plain text, longer than the header of a database\n".repeat(20),
    )
    .unwrap();
    let err = sqlite_error(DiskStorage::new(&path).err().expect("must be refused"));
    assert_eq!(err.sqlite_error_code(), Some(ErrorCode::NotADatabase));
    assert_eq!(err.to_string(), "file is not a database");
}

#[test]
fn a_path_that_cannot_be_opened_is_refused_with_the_path() {
    let dir = TestDir::new();
    let path = dir.file("missing").join("kv.db");
    let err = sqlite_error(DiskStorage::new(&path).err().expect("must be refused"));
    assert_eq!(err.sqlite_error_code(), Some(ErrorCode::CannotOpen));
    assert_eq!(
        err.to_string(),
        format!("unable to open database file: {}", path.display())
    );
}

#[tokio::test]
async fn a_write_waits_for_another_writer() {
    let dir = TestDir::new();
    let path = dir.file("kv.db");
    let store = DiskStorage::new(&path).unwrap();
    let other = rusqlite::Connection::open(&path).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    let (put, ()) = tokio::join!(store.put_raw("c", "a", "1"), async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        other.execute_batch("COMMIT").unwrap();
    });
    put.unwrap();
    assert_eq!(store.get_raw("c", "a").await.unwrap().as_deref(), Some("1"));
}
