// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What a request to the etcd HTTP API may leave out.
//!
//! etcd's requests are proto3 messages: `api/etcdserverpb/rpc.proto` and
//! `api/authpb/auth.proto` of etcd v3.6.10 (Apache-2.0), the release
//! `parity.manifest.toml` names. A field that is not there has the default
//! value of its type, and a field that carries that value is as good as not
//! there. etcd refuses some requests for what they leave out, a put without a
//! key for one (`server/etcdserver/api/v3rpc/key.go`); this server does too.

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use cave_etcd::b64;
use cave_etcd::models::*;
use cave_etcd::routes::create_router;
use cave_etcd::store::KvStore;
use proptest::prelude::*;
use serde::{de::DeserializeOwned, Serialize};
use serde_json::{json, Value};
use std::sync::Arc;
use tower::ServiceExt;

/// Reads `body` as a request and writes out every field it ended up with.
fn read<T: DeserializeOwned + Serialize>(body: Value) -> Result<Value, String> {
    let request: T = serde_json::from_value(body).map_err(|e| e.to_string())?;
    serde_json::to_value(request).map_err(|e| e.to_string())
}

async fn post(store: &Arc<KvStore>, path: &str, body: Value) -> (StatusCode, Value) {
    let request = Request::post(format!("/api/etcd/v3/{path}"))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = create_router(store.clone()).oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let text = String::from_utf8_lossy(&bytes).into_owned();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::String(text)),
    )
}

fn store_with(keys: &[&str]) -> Arc<KvStore> {
    let store = Arc::new(KvStore::new());
    for key in keys {
        store.put(&PutRequest {
            key: (*key).into(),
            value: format!("value of {key}"),
            lease: None,
            prev_kv: false,
        });
    }
    store
}

fn keys(store: &KvStore) -> Vec<String> {
    let mut keys: Vec<_> = store
        .snapshot_sender_iter_keys()
        .into_iter()
        .map(|key| String::from_utf8(key).unwrap())
        .collect();
    keys.sort();
    keys
}

fn b64(text: &str) -> String {
    b64::encode(text.as_bytes())
}

// ── Left out ──────────────────────────────────────────────────────────────

#[test]
fn a_range_needs_only_a_key() {
    assert_eq!(
        read::<RangeRequest>(json!({"key": "k"})),
        Ok(json!({
            "key": "k", "range_end": null, "limit": null, "revision": null,
            "keys_only": false, "count_only": false
        }))
    );
}

#[test]
fn a_put_needs_only_a_key() {
    assert_eq!(
        read::<PutRequest>(json!({"key": "k"})),
        Ok(json!({"key": "k", "value": "", "lease": null, "prev_kv": false}))
    );
}

#[test]
fn a_delete_needs_only_a_key() {
    assert_eq!(
        read::<DeleteRangeRequest>(json!({"key": "k"})),
        Ok(json!({"key": "k", "range_end": null, "prev_kv": false}))
    );
}

#[test]
fn a_transaction_can_leave_out_every_part() {
    assert_eq!(
        read::<TxnRequest>(json!({})),
        Ok(json!({"compare": [], "success": [], "failure": []}))
    );
    // EQUAL and VERSION are the first names of their enums.
    assert_eq!(
        read::<Compare>(json!({"key": "k"})),
        Ok(json!({
            "key": "k", "target": "Version", "result": "Equal",
            "value": null, "version": null, "mod_revision": null
        }))
    );
}

#[test]
fn a_compaction_needs_only_a_revision() {
    assert_eq!(
        read::<CompactionRequest>(json!({"revision": 3})),
        Ok(json!({"revision": 3, "physical": false}))
    );
}

#[test]
fn a_watch_needs_only_a_key() {
    assert_eq!(
        read::<WatchCreateRequest>(json!({"key": "k"})),
        Ok(json!({
            "key": "k", "range_end": null, "start_revision": null,
            "progress_notify": false, "prev_kv": false
        }))
    );
}

/// The server chooses the id of a lease; without a time the lease is the
/// shortest there is.
#[test]
fn a_lease_needs_only_what_names_it() {
    assert_eq!(
        read::<LeaseGrantRequest>(json!({"TTL": 60})),
        Ok(json!({"TTL": 60, "ID": null}))
    );
    assert_eq!(
        read::<LeaseGrantRequest>(json!({})),
        Ok(json!({"TTL": 0, "ID": null}))
    );
    assert_eq!(
        read::<LeaseTTLRequest>(json!({"ID": 7})),
        Ok(json!({"ID": 7, "keys": false}))
    );
}

#[test]
fn a_member_needs_only_its_addresses() {
    let urls = json!(["http://192.0.2.1:2380"]);
    assert_eq!(
        read::<MemberAddRequest>(json!({"peerURLs": urls})),
        Ok(json!({"peer_ur_ls": urls, "is_learner": false}))
    );
    assert_eq!(
        read::<MemberUpdateRequest>(json!({"ID": 1})),
        Ok(json!({"ID": 1, "peer_ur_ls": []}))
    );
}

/// GET, every member and NONE: the way to list the alarms.
#[test]
fn an_alarm_request_can_be_empty() {
    assert_eq!(
        read::<AlarmRequest>(json!({})),
        Ok(json!({"action": "Get", "member_id": 0, "alarm": "None"}))
    );
}

/// READ is the first name of the enum, and the least a permission can be.
#[test]
fn a_permission_without_a_type_is_one_to_read() {
    assert_eq!(
        read::<Permission>(json!({"key": "k"})),
        Ok(json!({"perm_type": "Read", "key": "k", "range_end": null}))
    );
}

// ── A default value is as good as nothing ─────────────────────────────────

/// "When limit is set to 0, it is treated as no limit", "if revision is less
/// or equal to zero, the range is over the newest key-value store", "a lease
/// value of 0 indicates no lease", "if ID is set to 0, the lessor chooses an
/// ID", "no start_revision is now", and an empty `range_end` is none.
#[test]
fn a_field_with_its_default_value_is_a_field_left_out() {
    assert_eq!(
        read::<RangeRequest>(json!({"key": "k", "range_end": "", "limit": 0, "revision": 0})),
        read::<RangeRequest>(json!({"key": "k", "keys_only": false, "count_only": false}))
    );
    assert_eq!(
        read::<PutRequest>(json!({"key": "k", "value": "v", "lease": 0})),
        read::<PutRequest>(json!({"key": "k", "value": "v", "prev_kv": false}))
    );
    assert_eq!(
        read::<DeleteRangeRequest>(json!({"key": "k", "range_end": ""})),
        read::<DeleteRangeRequest>(json!({"key": "k", "prev_kv": false}))
    );
    assert_eq!(
        read::<WatchCreateRequest>(json!({"key": "k", "range_end": "", "start_revision": 0})),
        read::<WatchCreateRequest>(json!({"key": "k", "progress_notify": false, "prev_kv": false}))
    );
    assert_eq!(
        read::<LeaseGrantRequest>(json!({"TTL": 60, "ID": 0})),
        read::<LeaseGrantRequest>(json!({"TTL": 60}))
    );
}

#[tokio::test]
async fn a_limit_of_0_is_no_limit() {
    let store = store_with(&["/a/1", "/a/2"]);
    let range = json!({"key": b64("/a/"), "range_end": b64("/a0"), "limit": 0});
    let (status, answer) = post(&store, "kv/range", range).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["kvs"].as_array().unwrap().len(), 2);
    assert_eq!(answer["more"], false);
}

// ── Names ─────────────────────────────────────────────────────────────────

/// proto3's JSON takes a field by its name in the .proto file and by that name
/// in lowerCamelCase. An optional field under a name that is not known would
/// not be missed any more, so both have to be.
#[test]
fn both_spellings_of_a_field_are_read() {
    fn same<T: DeserializeOwned + Serialize>(proto: Value, camel: Value) {
        assert_eq!(read::<T>(proto.clone()), read::<T>(camel), "{proto}");
        assert!(read::<T>(proto).is_ok());
    }
    same::<RangeRequest>(
        json!({"key": "k", "range_end": "l", "keys_only": true, "count_only": true}),
        json!({"key": "k", "rangeEnd": "l", "keysOnly": true, "countOnly": true}),
    );
    same::<PutRequest>(
        json!({"key": "k", "value": "v", "prev_kv": true}),
        json!({"key": "k", "value": "v", "prevKv": true}),
    );
    same::<DeleteRangeRequest>(
        json!({"key": "k", "range_end": "l", "prev_kv": true}),
        json!({"key": "k", "rangeEnd": "l", "prevKv": true}),
    );
    same::<WatchCreateRequest>(
        json!({"key": "k", "range_end": "l", "start_revision": 3, "progress_notify": true, "prev_kv": true}),
        json!({"key": "k", "rangeEnd": "l", "startRevision": 3, "progressNotify": true, "prevKv": true}),
    );
}

/// These four are not snake_case in etcd; the names this crate made of them
/// go on working.
#[test]
fn the_names_etcd_has_are_read_next_to_the_ones_of_this_crate() {
    assert_eq!(
        read::<MemberAddRequest>(json!({"peerURLs": ["a"], "isLearner": true})),
        read::<MemberAddRequest>(json!({"peer_ur_ls": ["a"], "is_learner": true}))
    );
    assert_eq!(
        read::<MemberUpdateRequest>(json!({"ID": 1, "peerURLs": ["a"]})),
        read::<MemberUpdateRequest>(json!({"ID": 1, "peer_ur_ls": ["a"]}))
    );
    assert_eq!(
        read::<AlarmRequest>(json!({"action": "Activate", "memberID": 5, "alarm": "Nospace"})),
        read::<AlarmRequest>(json!({"action": "Activate", "member_id": 5, "alarm": "Nospace"}))
    );
    assert_eq!(
        read::<Permission>(json!({"key": "k", "permType": "Write"})),
        read::<Permission>(json!({"key": "k", "perm_type": "Write"}))
    );
}

// ── Refused, as etcd refuses it ───────────────────────────────────────────

#[tokio::test]
async fn a_request_without_what_it_is_about_is_refused() {
    let store = store_with(&["k"]);
    let before = store.current_revision();
    for (path, body) in [
        ("kv/range", json!({})),
        ("kv/put", json!({"value": b64("v")})),
        ("kv/deleterange", json!({"range_end": b64("z")})),
        ("kv/compaction", json!({"physical": true})),
        ("watch", json!({"range_end": b64("z")})),
        // etcd's own envelope is not read, and must not pass for a watch.
        ("watch", json!({"create_request": {"key": b64("k")}})),
        ("lease/revoke", json!({})),
        ("lease/keepalive", json!({})),
        ("lease/timetolive", json!({"keys": true})),
        ("cluster/member/add", json!({"isLearner": true})),
        ("cluster/member/remove", json!({})),
        ("cluster/member/promote", json!({})),
        // An account whose password is the empty one is nobody's wish.
        ("auth/user/add", json!({"name": "n"})),
        ("auth/user/changepw", json!({"name": "n"})),
        ("auth/role/grant", json!({"name": "n"})),
    ] {
        let (status, answer) = post(&store, path, body.clone()).await;
        assert!(status.is_client_error(), "{path} {body}: {status} {answer}");
    }
    assert_eq!(store.current_revision(), before);
    assert_eq!(keys(&store), ["k"]);
}

/// `ignore_value` and `ignore_lease` ask the server to keep what the key has.
/// It cannot do that yet, and must not store an empty value instead.
#[tokio::test]
async fn a_put_that_is_to_keep_the_value_does_not_drop_it() {
    let store = store_with(&["k"]);
    for flag in ["ignore_value", "ignoreValue", "ignore_lease", "ignoreLease"] {
        let body = json!({"key": b64("k"), flag: true});
        let (status, answer) = post(&store, "kv/put", body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{flag}: {answer}");
        let body = json!({"key": b64("other"), "value": b64("v"), flag: false});
        let (status, answer) = post(&store, "kv/put", body).await;
        assert_eq!(status, StatusCode::OK, "{flag}: {answer}");
    }
    let (_, answer) = post(&store, "kv/range", json!({"key": b64("k")})).await;
    assert_eq!(answer["kvs"][0]["version"], 1);
}

// ── Keys and ranges ───────────────────────────────────────────────────────

/// "If range_end is '\0', the range is all keys greater than or equal to the
/// key argument": what a client sends for the prefix that is empty.
#[tokio::test]
async fn a_range_that_ends_in_a_zero_byte_has_no_end() {
    let store = store_with(&["a", "b", "ÿ", "語"]);
    let from_b = json!({"key": b64("b"), "range_end": b64("\0")});

    let (status, answer) = post(&store, "kv/range", from_b.clone()).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["count"], 3);
    let at_revision = json!({"key": b64("b"), "range_end": b64("\0"), "revision": 4});
    let (_, answer) = post(&store, "kv/range", at_revision).await;
    assert_eq!(answer["count"], 2);

    let (_, answer) = post(&store, "watch", from_b.clone()).await;
    let watch = store
        .get_watch_config(answer["watch_id"].as_i64().unwrap())
        .unwrap();
    assert!(KvStore::key_matches_watch("語".as_bytes(), &watch));
    assert!(!KvStore::key_matches_watch(b"a", &watch));

    let (_, answer) = post(&store, "kv/deleterange", from_b).await;
    assert_eq!(answer["deleted"], 3);
    assert_eq!(keys(&store), ["a"]);
}

/// The key of a watch is base-64 text, as it is in every other request.
#[tokio::test]
async fn a_watch_sees_the_key_it_is_for() {
    let store = store_with(&["/a/1", "/b"]);
    let watch = json!({"key": b64("/a/"), "range_end": b64("/a0"), "start_revision": 1});
    let (status, answer) = post(&store, "watch", watch).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["events"].as_array().unwrap().len(), 1);
}

/// Where the keys with a prefix end: the prefix with its last byte one higher
/// (`clientv3.GetPrefixRangeEnd`), or `\0` where there is no higher one.
fn prefix_end(prefix: &str) -> Vec<u8> {
    let mut end = prefix.as_bytes().to_vec();
    while let Some(last) = end.pop() {
        if last < 0xff {
            end.push(last + 1);
            return end;
        }
    }
    vec![0]
}

/// Text around the places where the bytes of UTF-8 change their shape.
fn text(length: std::ops::Range<usize>) -> impl Strategy<Value = String> {
    let characters = prop::sample::select(vec![
        '\0',
        'a',
        '~',
        '\u{7f}',
        '\u{80}',
        'ÿ',
        'Ā',
        'п',
        'р',
        '\u{7ff}',
        '\u{800}',
        '\u{d7ff}',
        '\u{e000}',
        '\u{ffff}',
        '\u{10000}',
        '\u{10ffff}',
    ]);
    prop::collection::vec(characters, length).prop_map(String::from_iter)
}

proptest! {
    /// The end of a prefix is often no text, `d0 c0` for `п`. The keys in the
    /// range are the ones with the prefix all the same, and no others.
    #[test]
    fn a_prefix_holds_the_keys_that_start_with_it(
        prefix in text(1..3),
        others in prop::collection::btree_set(text(1..4), 0..20),
        rests in prop::collection::btree_set(text(0..3), 0..5),
    ) {
        let mut all = others;
        all.extend(rests.iter().map(|rest| format!("{prefix}{rest}")));
        let all: Vec<&str> = all.iter().map(String::as_str).collect();
        let (with, without): (Vec<_>, Vec<_>) =
            all.iter().copied().partition(|key| key.starts_with(&prefix));

        let store = store_with(&all);
        let range = json!({
            "key": b64(&prefix),
            "range_end": b64::encode(&prefix_end(&prefix)),
        });
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let (status, found) = runtime.block_on(post(&store, "kv/range", range.clone()));
        prop_assert_eq!(status, StatusCode::OK);
        prop_assert_eq!(found["count"].as_u64(), Some(with.len() as u64));
        let (_, gone) = runtime.block_on(post(&store, "kv/deleterange", range));
        prop_assert_eq!(gone["deleted"].as_u64(), Some(with.len() as u64));
        prop_assert_eq!(keys(&store), without);
    }
}
