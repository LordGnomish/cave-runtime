// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! A snapshot in the format of etcd: the file of its database, which is
//! bbolt's.
//!
//! `etcdctl snapshot save` keeps what the server sends, and `etcdutl snapshot
//! restore` makes a member of etcd out of it. The format of the file is that of
//! bbolt v1.4 (`internal/common/{meta,page,bucket}.go`, MIT), version 2, and
//! what is in it is in `server/storage/schema` of etcd (Apache-2.0).
//! The file is written in one go and never changed, so there are no free pages.

use crate::kv;
use crate::pb::authpb;
use crate::store::KvStore;
use crate::version;
use prost::Message;
use std::collections::BTreeMap;

const PAGE: usize = 4096;
/// Of a page, and of an entry in it.
const HEADER: usize = 16;

const BRANCH: u16 = 0x01;
const LEAF: u16 = 0x02;
const META: u16 = 0x04;
const FREE: u16 = 0x10;

/// The flag of an entry that is a bucket.
const IS_BUCKET: u32 = 1;

pub(crate) type Bucket = BTreeMap<Vec<u8>, Vec<u8>>;

struct Entry<'a> {
    flags: u32,
    key: &'a [u8],
    value: &'a [u8],
}

struct File {
    bytes: Vec<u8>,
}

impl File {
    fn next_page(&self) -> u64 {
        (self.bytes.len() / PAGE) as u64
    }

    /// Adds a page, which goes on in the next ones if it is too long for one.
    fn page(&mut self, flags: u16, count: usize, content: &[u8]) -> u64 {
        let id = self.next_page();
        let pages = (HEADER + content.len()).div_ceil(PAGE);
        self.bytes.extend(id.to_le_bytes());
        self.bytes.extend(flags.to_le_bytes());
        self.bytes.extend((count as u16).to_le_bytes());
        self.bytes.extend((pages as u32 - 1).to_le_bytes());
        self.bytes.extend(content);
        self.bytes.resize((id as usize + pages) * PAGE, 0);
        id
    }

    /// Adds a tree of entries that are sorted by key. Returns its root.
    fn tree(&mut self, entries: &[Entry]) -> u64 {
        let size = |entry: &Entry| entry.key.len() + entry.value.len();
        let mut level: Vec<(&[u8], u64)> = Vec::new();
        for leaf in pages(entries, size) {
            let mut heads: Vec<u8> = Vec::new();
            let mut data: Vec<u8> = Vec::new();
            for (i, entry) in leaf.iter().enumerate() {
                let position = (leaf.len() - i) * HEADER + data.len();
                heads.extend(entry.flags.to_le_bytes());
                heads.extend((position as u32).to_le_bytes());
                heads.extend((entry.key.len() as u32).to_le_bytes());
                heads.extend((entry.value.len() as u32).to_le_bytes());
                data.extend(entry.key);
                data.extend(entry.value);
            }
            heads.extend(data);
            let id = self.page(LEAF, leaf.len(), &heads);
            level.push((leaf.first().map_or(&[], |entry| entry.key), id));
        }
        while level.len() > 1 {
            let mut above = Vec::new();
            for branch in pages(&level, |(key, _)| key.len()) {
                let mut heads: Vec<u8> = Vec::new();
                let mut data: Vec<u8> = Vec::new();
                for (i, (key, id)) in branch.iter().enumerate() {
                    let position = (branch.len() - i) * HEADER + data.len();
                    heads.extend((position as u32).to_le_bytes());
                    heads.extend((key.len() as u32).to_le_bytes());
                    heads.extend(id.to_le_bytes());
                    data.extend(*key);
                }
                heads.extend(data);
                above.push((branch[0].0, self.page(BRANCH, branch.len(), &heads)));
            }
            level = above;
        }
        level[0].1
    }
}

/// Divides entries into pages, of two at least where there are two, so that
/// every level of a tree is shorter than the one below. There is always a page.
fn pages<T>(entries: &[T], size: impl Fn(&T) -> usize) -> Vec<&[T]> {
    let mut pages = Vec::new();
    let (mut start, mut filled) = (0, HEADER);
    for (i, entry) in entries.iter().enumerate() {
        let more = HEADER + size(entry);
        if filled + more > PAGE && i - start >= 2 {
            pages.push(&entries[start..i]);
            (start, filled) = (i, HEADER);
        }
        filled += more;
    }
    pages.push(&entries[start..]);
    pages
}

/// `Meta.Sum64`: FNV-1a.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// The file with these buckets in it.
pub(crate) fn file(buckets: &BTreeMap<&str, Bucket>) -> Vec<u8> {
    let mut file = File {
        bytes: vec![0; 2 * PAGE],
    };
    let free = file.page(FREE, 0, &[]);
    let mut roots = Vec::new();
    for (name, bucket) in buckets {
        let entries = bucket.iter().map(|(key, value)| Entry {
            flags: 0,
            key,
            value,
        });
        let root = file.tree(&entries.collect::<Vec<_>>());
        // The root of the bucket, and its sequence.
        roots.push((name, [root.to_le_bytes(), [0; 8]].concat()));
    }
    let entries = roots.iter().map(|(name, value)| Entry {
        flags: IS_BUCKET,
        key: name.as_bytes(),
        value,
    });
    let root = file.tree(&entries.collect::<Vec<_>>());
    let end = file.next_page();
    for id in 0..2_u64 {
        let mut meta = Vec::new();
        meta.extend(0xed0c_daed_u32.to_le_bytes());
        meta.extend(2_u32.to_le_bytes());
        meta.extend((PAGE as u32).to_le_bytes());
        meta.extend(0_u32.to_le_bytes());
        for number in [root, 0, free, end, id] {
            meta.extend(number.to_le_bytes());
        }
        meta.extend(fnv1a(&meta).to_le_bytes());
        let page = &mut file.bytes[id as usize * PAGE..][..HEADER + meta.len()];
        page[..8].copy_from_slice(&id.to_le_bytes());
        page[8..10].copy_from_slice(&META.to_le_bytes());
        page[HEADER..].copy_from_slice(&meta);
    }
    file.bytes
}

/// `leasepb.Lease`.
#[derive(Clone, PartialEq, prost::Message)]
struct StoredLease {
    #[prost(int64, tag = "1")]
    id: i64,
    #[prost(int64, tag = "2")]
    ttl: i64,
}

/// What etcd would have in its database.
pub(crate) fn buckets(store: &KvStore) -> BTreeMap<&'static str, Bucket> {
    let mut buckets: BTreeMap<&str, Bucket> = [
        "alarm",
        "auth",
        "authRoles",
        "authUsers",
        "cluster",
        "key",
        "lease",
        "members",
        "members_removed",
        "meta",
    ]
    .map(|name| (name, Bucket::new()))
    .into();
    let mut put = |bucket: &str, key: &[u8], value: Vec<u8>| {
        if let Some(bucket) = buckets.get_mut(bucket) {
            bucket.insert(key.to_vec(), value);
        }
    };

    // Nothing is written meanwhile, so the leases are those of the keys.
    let writer = store.writer();
    let (revision, compacted) = {
        let keys = store.keys();
        for (rev, entry) in keys.history() {
            let (key, value) = kv::stored(*rev, entry);
            put("key", &key, value);
        }
        (keys.revision, keys.compacted)
    };
    for (id, ttl) in store.leases_and_ttls() {
        put(
            "lease",
            &id.to_be_bytes(),
            StoredLease { id, ttl }.encode_to_vec(),
        );
    }
    drop(writer);

    let header = store.header();
    put("meta", b"consistent_index", revision.to_be_bytes().into());
    put("meta", b"term", header.raft_term.to_be_bytes().into());
    put("meta", b"storageVersion", version::storage().into());
    put("cluster", b"clusterVersion", version::storage().into());
    if compacted > 0 {
        let compacted = kv::revision_key((compacted, 0), false);
        put("meta", b"scheduledCompactRev", compacted.clone());
        put("meta", b"finishedCompactRev", compacted);
    }
    let members = store.member_list().members;
    let voters = members.iter().filter(|member| !member.is_learner);
    let voters: Vec<u64> = voters.map(|member| member.id).collect();
    let state = serde_json::json!({ "voters": voters, "auto_leave": false });
    put("meta", b"confState", state.to_string().into());
    for member in &members {
        let value = serde_json::json!({
            "id": member.id,
            "peerURLs": member.peer_urls,
            "name": member.name,
            "clientURLs": member.client_urls,
        });
        let key = format!("{:x}", member.id);
        put("members", key.as_bytes(), value.to_string().into());
    }
    for alarm in crate::grpc::alarms(store) {
        put("alarm", &alarm.encode_to_vec(), Vec::new());
    }

    let saved = store.auth_snapshot();
    let (users, roles) = saved
        .map(|auth| (auth.users, auth.roles))
        .unwrap_or_default();
    put(
        "auth",
        b"authEnabled",
        vec![u8::from(store.auth_is_enabled())],
    );
    put(
        "auth",
        b"authRevision",
        store.auth_revision().to_be_bytes().into(),
    );
    for user in users {
        let options = authpb::UserAddOptions {
            no_password: user.no_password,
        };
        let value = authpb::User {
            name: user.name.clone().into_bytes(),
            password: user.password.into_bytes(),
            roles: user.roles,
            options: Some(options),
        };
        put("authUsers", user.name.as_bytes(), value.encode_to_vec());
    }
    for role in roles {
        let permissions = role.key_permission.into_iter();
        let value = authpb::Role {
            name: role.name.clone().into_bytes(),
            key_permission: permissions.map(crate::grpc::permission_of_etcd).collect(),
        };
        put("authRoles", role.name.as_bytes(), value.encode_to_vec());
    }
    buckets
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::LeaseGrantRequest;
    use crate::pb;

    fn number<const N: usize>(bytes: &[u8]) -> u64 {
        let mut whole = [0; 8];
        whole[..N].copy_from_slice(&bytes[..N]);
        u64::from_le_bytes(whole)
    }

    /// Reads the tree below a page the way bbolt does, and checks its order.
    fn walk(file: &[u8], page: u64) -> Bucket {
        let start = page as usize * PAGE;
        let header = &file[start..];
        assert_eq!(number::<8>(header), page);
        let (flags, count) = (number::<2>(&header[8..]) as u16, number::<2>(&header[10..]));
        let mut found = Bucket::new();
        for i in 0..count as usize {
            let entry = &header[HEADER * (i + 1)..];
            let field = |n: usize| number::<4>(&entry[4 * n..]) as usize;
            if flags == BRANCH {
                let key = &entry[field(0)..][..field(1)];
                let below = walk(file, number::<8>(&entry[8..]));
                assert_eq!(below.keys().next().map(Vec::as_slice), Some(key));
                assert!(found.keys().next_back() < below.keys().next());
                found.extend(below);
            } else {
                assert_eq!(flags, LEAF);
                let key = entry[field(1)..][..field(2)].to_vec();
                let value = entry[field(1) + field(2)..][..field(3)].to_vec();
                assert!(found.keys().next_back() < Some(&key));
                found.insert(key, value);
            }
        }
        found
    }

    /// The buckets of a file, from the newer one of its two first pages.
    fn read(file: &[u8]) -> BTreeMap<String, Bucket> {
        for (id, meta) in [(0, &file[HEADER..]), (1, &file[PAGE + HEADER..])] {
            assert_eq!(number::<4>(meta), 0xed0c_daed);
            assert_eq!(number::<8>(&meta[48..]), id);
            assert_eq!(number::<8>(&meta[56..]), fnv1a(&meta[..56]));
            assert_eq!(number::<8>(&meta[40..]) as usize * PAGE, file.len());
        }
        let root = walk(file, number::<8>(&file[PAGE + HEADER + 16..]));
        let bucket = |(name, value): (Vec<u8>, Vec<u8>)| {
            let name = String::from_utf8(name).expect("a name");
            (name, walk(file, number::<8>(&value)))
        };
        root.into_iter().map(bucket).collect()
    }

    #[test]
    fn every_entry_is_found_again() {
        let entry = |n: usize| {
            let key = format!("{n:05}").into_bytes();
            // Some have a page of their own, or several.
            let value = vec![
                n as u8;
                if n.is_multiple_of(97) {
                    3 * PAGE
                } else {
                    n % 50
                }
            ];
            (key, value)
        };
        for count in [0, 1, 2, 60, 5000] {
            let many: Bucket = (0..count).map(entry).collect();
            // Keys that fill a page make branches of two.
            let long = |n: usize| (vec![n as u8; PAGE], Vec::new());
            let long: Bucket = (0..count.min(9)).map(long).collect();
            let buckets = BTreeMap::from([("long", long), ("many", many), ("none", Bucket::new())]);
            let found = read(&file(&buckets));
            assert!(found.keys().eq(buckets.keys()), "{count}");
            assert!(found.values().eq(buckets.values()), "{count}");
        }
    }

    #[test]
    fn a_snapshot_has_what_etcd_starts_with() {
        let store = KvStore::new();
        let put = |key: &str, lease| {
            let put = pb::PutRequest {
                key: key.into(),
                value: b"\xff".to_vec(),
                lease,
                ..Default::default()
            };
            store.writer().kv_put(&put).unwrap();
        };
        let lease = LeaseGrantRequest {
            ttl: 60,
            id: Some(7),
        };
        store.writer().lease_grant(&lease).unwrap();
        put("a", 7);
        put("b", 0);
        put("b", 0);
        store.compact_v2(4).unwrap();
        put("c", 0);
        let found = read(&store.snapshot_file());
        let keys: Vec<_> = found["key"].keys().cloned().collect();
        assert_eq!(keys, [2, 4, 5].map(|n| kv::revision_key((n, 0), false)));
        let first = pb::KeyValue::decode(found["key"][&keys[0]].as_slice()).unwrap();
        assert_eq!((first.key.as_slice(), first.lease), (&b"a"[..], 7));
        let lease = &found["lease"][&7_u64.to_be_bytes().to_vec()];
        let expected = StoredLease { id: 7, ttl: 60 };
        assert_eq!(StoredLease::decode(lease.as_slice()), Ok(expected));
        let meta = |name: &str| found["meta"][name.as_bytes()].clone();
        assert_eq!(meta("finishedCompactRev"), keys[1]);
        assert_eq!(meta("consistent_index"), 5_u64.to_be_bytes());
        let version = store.version().etcdcluster.into_bytes();
        assert_eq!(meta("storageVersion"), version);
        assert_eq!(found["cluster"][&b"clusterVersion"[..]], version);
        assert_eq!(found["auth"][&b"authEnabled"[..]], [0]);
        assert_eq!(found["members"].len(), 1);
    }

    /// A store that was put back from a snapshot reads as before, and says of
    /// what came before the snapshot that it is not there any more.
    #[test]
    fn a_store_from_a_snapshot_does_not_make_up_a_past() {
        let store = KvStore::new();
        for value in ["1", "2", "3"] {
            let put = crate::models::PutRequest {
                key: "a".into(),
                value: value.into(),
                lease: None,
                prev_kv: false,
            };
            store.put(&put);
        }
        let (blob, sum) = KvStore::assemble_chunks(&store.snapshot_stream()).unwrap();
        let restored = KvStore::new();
        restored.restore_snapshot(&blob, &sum).unwrap();
        let at = |revision| pb::RangeRequest {
            key: b"a".to_vec(),
            revision,
            ..Default::default()
        };
        assert_eq!(restored.kv_range(&at(4)).unwrap().kvs[0].value, b"3");
        assert!(restored.kv_range(&at(3)).is_err());
    }
}
