// SPDX-License-Identifier: AGPL-3.0-or-later
// Ported in part from aquasecurity/trivy-db, Apache-2.0: Copyright 2019-2020 Aqua Security Software Ltd.
// Source: aquasecurity/trivy-db@2034dd8 pkg/db/db.go
//! Persistent store in a SQLite file.
//!
//! Bucket layout (mirrors trivy-db's bbolt buckets):
//!
//! | tree           | key                          | value           |
//! |----------------|------------------------------|-----------------|
//! | `vulns`        | `<CVE-ID>`                   | `Vulnerability` |
//! | `advisories`   | `<ecosystem>:<pkg>:<vuln-id>`| `Advisory`      |
//! | `pkg_index`    | `<ecosystem>:<pkg>`          | list of vuln-ids|
//! | `iac_rules`    | `<rule-id>`                  | `IacRule`       |
//! | `iac_provider` | `<provider>:<rule-id>`       | (presence)      |
//!
//! Each value is JSON-encoded for simplicity and forward-compat with trivy
//! exports. `pkg_index` is maintained on `put_advisory` for O(1) lookups. All
//! trees are in one table, and what belongs together is written in one
//! transaction.

use crate::{
    Advisory, IacRule, IacRuleDb, LangAdvisoryDb, OsAdvisoryDb, Result, VulnDb, Vulnerability,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Serialize, de::DeserializeOwned};
use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};

const TREE_VULNS: &str = "vulns";
const TREE_ADVISORIES: &str = "advisories";
const TREE_PKG_INDEX: &str = "pkg_index";
const TREE_IAC_RULES: &str = "iac_rules";
const TREE_IAC_PROVIDER: &str = "iac_provider";

/// The file in the folder of a store.
const FILE: &str = "scan.sqlite";

const TABLE: &str = "CREATE TABLE IF NOT EXISTS entries (
    tree TEXT NOT NULL,
    key TEXT NOT NULL,
    value BLOB NOT NULL,
    PRIMARY KEY (tree, key)
) WITHOUT ROWID";

/// SQLite-backed implementation of the full VulnDb / IacRuleDb surface.
pub struct SqliteStore {
    db: Mutex<Connection>,
}

fn put(db: &Connection, tree: &str, key: &str, value: &impl Serialize) -> Result<()> {
    db.execute(
        "INSERT INTO entries (tree, key, value) VALUES (?1, ?2, ?3)
         ON CONFLICT (tree, key) DO UPDATE SET value = excluded.value",
        params![tree, key, serde_json::to_vec(value)?],
    )?;
    Ok(())
}

fn get<T: DeserializeOwned>(db: &Connection, tree: &str, key: &str) -> Result<Option<T>> {
    let value: Option<Vec<u8>> = db
        .query_row(
            "SELECT value FROM entries WHERE tree = ?1 AND key = ?2",
            params![tree, key],
            |row| row.get(0),
        )
        .optional()?;
    Ok(value
        .map(|bytes| serde_json::from_slice(&bytes))
        .transpose()?)
}

impl SqliteStore {
    /// Open or create a store in the folder `path`, which is made if absent.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        std::fs::create_dir_all(path.as_ref())?;
        Self::with(Connection::open(path.as_ref().join(FILE))?)
    }

    /// In-memory temporary store — handy for tests.
    pub fn temporary() -> Result<Self> {
        Self::with(Connection::open_in_memory()?)
    }

    fn with(db: Connection) -> Result<Self> {
        db.execute(TABLE, [])?;
        Ok(Self { db: Mutex::new(db) })
    }

    /// The connection. A transaction that a panic has ended is rolled back, so
    /// the lock is good after one.
    fn db(&self) -> MutexGuard<'_, Connection> {
        self.db.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn count(&self, tree: &str) -> Result<usize> {
        let count: i64 = self.db().query_row(
            "SELECT count(*) FROM entries WHERE tree = ?1",
            [tree],
            |row| row.get(0),
        )?;
        Ok(usize::try_from(count).unwrap_or(0))
    }

    fn advisory_key(eco: &str, pkg: &str, vuln_id: &str) -> String {
        format!("{eco}:{pkg}:{vuln_id}")
    }

    fn pkg_index_key(eco: &str, pkg: &str) -> String {
        format!("{eco}:{pkg}")
    }

    fn iac_provider_key(provider: &str, id: &str) -> String {
        format!("{provider}:{id}")
    }

    fn advisories_via_index(&self, eco: &str, pkg: &str) -> Result<Vec<Advisory>> {
        let db = self.db();
        let ids: Option<Vec<String>> = get(&db, TREE_PKG_INDEX, &Self::pkg_index_key(eco, pkg))?;
        let mut out = Vec::new();
        for id in ids.unwrap_or_default() {
            out.extend(get(
                &db,
                TREE_ADVISORIES,
                &Self::advisory_key(eco, pkg, &id),
            )?);
        }
        Ok(out)
    }
}

impl VulnDb for SqliteStore {
    fn put_vuln(&self, v: &Vulnerability) -> Result<()> {
        put(&self.db(), TREE_VULNS, &v.id, v)
    }

    fn get_vuln(&self, id: &str) -> Result<Option<Vulnerability>> {
        get(&self.db(), TREE_VULNS, id)
    }

    fn put_advisory(&self, a: &Advisory) -> Result<()> {
        let (eco, pkg, id) = (&a.ecosystem, &a.package_name, &a.vulnerability_id);
        let mut db = self.db();
        let change = db.transaction()?;
        put(
            &change,
            TREE_ADVISORIES,
            &Self::advisory_key(eco, pkg, id),
            a,
        )?;
        let key = Self::pkg_index_key(eco, pkg);
        let mut ids: Vec<String> = get(&change, TREE_PKG_INDEX, &key)?.unwrap_or_default();
        if !ids.contains(id) {
            ids.push(id.clone());
            put(&change, TREE_PKG_INDEX, &key, &ids)?;
        }
        change.commit()?;
        Ok(())
    }

    fn count_vulns(&self) -> Result<usize> {
        self.count(TREE_VULNS)
    }

    fn count_advisories(&self) -> Result<usize> {
        self.count(TREE_ADVISORIES)
    }
}

impl OsAdvisoryDb for SqliteStore {
    fn advisories_for_pkg(&self, ecosystem: &str, package: &str) -> Result<Vec<Advisory>> {
        self.advisories_via_index(ecosystem, package)
    }
}

impl LangAdvisoryDb for SqliteStore {
    fn advisories_for_lang_pkg(&self, ecosystem: &str, package: &str) -> Result<Vec<Advisory>> {
        self.advisories_via_index(ecosystem, package)
    }
}

impl IacRuleDb for SqliteStore {
    fn put_rule(&self, r: &IacRule) -> Result<()> {
        let mut db = self.db();
        let change = db.transaction()?;
        put(&change, TREE_IAC_RULES, &r.id, r)?;
        let key = Self::iac_provider_key(&r.provider, &r.id);
        put(&change, TREE_IAC_PROVIDER, &key, &true)?;
        change.commit()?;
        Ok(())
    }

    fn get_rule(&self, id: &str) -> Result<Option<IacRule>> {
        get(&self.db(), TREE_IAC_RULES, id)
    }

    fn rules_for_provider(&self, provider: &str) -> Result<Vec<IacRule>> {
        let db = self.db();
        // Every key that begins with "<provider>:", in order: the next character
        // after ':' is ';'.
        let mut keys = db.prepare(
            "SELECT key FROM entries WHERE tree = ?1 AND key >= ?2 AND key < ?3 ORDER BY key",
        )?;
        let (from, to) = (format!("{provider}:"), format!("{provider};"));
        let keys = keys.query_map(params![TREE_IAC_PROVIDER, from, to], |row| {
            row.get::<_, String>(0)
        })?;
        let mut out = Vec::new();
        for key in keys {
            out.extend(get(&db, TREE_IAC_RULES, &key?[from.len()..])?);
        }
        Ok(out)
    }
}
