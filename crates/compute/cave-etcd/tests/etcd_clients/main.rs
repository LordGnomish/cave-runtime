// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What etcd's own clients ask for, over gRPC.
//!
//! The answers were compared with those of the release of etcd that
//! `parity.manifest.toml` names; where a number or a text is not obvious, it is
//! one that etcd gave.

mod calls;
mod http;
mod keys;
mod leases;
mod maintenance;
mod numbers;
mod several_nodes;
mod streams;
mod users;
mod watches;

use axum::Router;
use cave_etcd::pb::{
    self, auth_client::AuthClient, cluster_client::ClusterClient, compare, kv_client::KvClient,
    lease_client::LeaseClient, maintenance_client::MaintenanceClient, request_op::Request as Op,
    watch_client::WatchClient,
};
use cave_etcd::raft_bridge::SharedRaftBridge;
use cave_etcd::store::KvStore;
use std::sync::Arc;
use tonic::{Code, Request, Response, Status};

/// The routes of port 2379, and clients that need no connection for them.
struct Server {
    store: Arc<KvStore>,
    routes: Router,
}

impl Server {
    fn new() -> Self {
        Self::with(None)
    }

    fn with(bridge: Option<SharedRaftBridge>) -> Self {
        let store = Arc::new(KvStore::new());
        let routes = cave_etcd::router_with_bridge(store.clone(), bridge);
        Self { store, routes }
    }

    fn kv(&self) -> KvClient<Router> {
        // As etcd's client, which takes answers of any size.
        KvClient::new(self.routes.clone()).max_decoding_message_size(usize::MAX)
    }

    fn watch(&self) -> WatchClient<Router> {
        WatchClient::new(self.routes.clone()).max_decoding_message_size(usize::MAX)
    }

    fn lease(&self) -> LeaseClient<Router> {
        LeaseClient::new(self.routes.clone())
    }

    fn cluster(&self) -> ClusterClient<Router> {
        ClusterClient::new(self.routes.clone())
    }

    fn maintenance(&self) -> MaintenanceClient<Router> {
        MaintenanceClient::new(self.routes.clone())
    }

    fn auth(&self) -> AuthClient<Router> {
        AuthClient::new(self.routes.clone())
    }

    async fn put(&self, key: impl AsRef<[u8]>, value: impl AsRef<[u8]>) -> i64 {
        let resp = self.kv().put(put(key, value)).await;
        revision(&ok(resp).header)
    }

    async fn delete(&self, key: &str, range_end: &str) -> pb::DeleteRangeResponse {
        let req = pb::DeleteRangeRequest {
            key: key.into(),
            range_end: range_end.into(),
            prev_kv: true,
        };
        ok(self.kv().delete_range(req).await)
    }

    async fn range(&self, req: pb::RangeRequest) -> pb::RangeResponse {
        ok(self.kv().range(req).await)
    }

    /// The value of a key.
    async fn get(&self, key: impl AsRef<[u8]>) -> Option<Vec<u8>> {
        let mut found = self.range(one(key)).await;
        found.kvs.pop().map(|kv| kv.value)
    }

    async fn compact(&self, revision: i64) -> Result<Response<pb::CompactionResponse>, Status> {
        let req = pb::CompactionRequest {
            revision,
            physical: false,
        };
        self.kv().compact(req).await
    }
}

fn put(key: impl AsRef<[u8]>, value: impl AsRef<[u8]>) -> pb::PutRequest {
    pb::PutRequest {
        key: key.as_ref().to_vec(),
        value: value.as_ref().to_vec(),
        ..Default::default()
    }
}

fn one(key: impl AsRef<[u8]>) -> pb::RangeRequest {
    pb::RangeRequest {
        key: key.as_ref().to_vec(),
        ..Default::default()
    }
}

/// Every key.
fn all() -> pb::RangeRequest {
    pb::RangeRequest {
        range_end: vec![0],
        ..one([0])
    }
}

fn op(request: Op) -> pb::RequestOp {
    pb::RequestOp {
        request: Some(request),
    }
}

/// That the last change of a key was in a revision, 0 if it is not there. This
/// is what Kubernetes compares.
fn changed_in(key: &str, revision: i64) -> pb::Compare {
    pb::Compare {
        result: compare::CompareResult::Equal.into(),
        target: compare::CompareTarget::Mod.into(),
        key: key.into(),
        target_union: Some(compare::TargetUnion::ModRevision(revision)),
        ..Default::default()
    }
}

/// A request with a token.
fn with<T>(token: &str, message: T) -> Request<T> {
    let mut request = Request::new(message);
    let token = token.parse().expect("a token is text");
    request.metadata_mut().insert("token", token);
    request
}

fn ok<T>(answer: Result<Response<T>, Status>) -> T {
    match answer {
        Ok(answer) => answer.into_inner(),
        Err(status) => panic!("{:?}: {}", status.code(), status.message()),
    }
}

/// The code and the text of a refusal.
#[track_caller]
fn refused<T>(answer: Result<Response<T>, Status>, code: Code, text: &str) {
    match answer {
        Ok(_) => panic!("this was answered, not refused with {text}"),
        Err(status) => assert_eq!((status.code(), status.message()), (code, text)),
    }
}

fn revision(header: &Option<pb::ResponseHeader>) -> i64 {
    let header = header.as_ref().expect("an answer has a header");
    assert_ne!(header.member_id, 0);
    header.revision
}

fn texts(kvs: &[pb::KeyValue]) -> Vec<String> {
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    let texts = kvs.iter();
    texts
        .map(|kv| format!("{}={}", text(&kv.key), text(&kv.value)))
        .collect()
}
