// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What the store and its gRPC services measure, with the names, the types and
//! the labels of etcd 3.7.5 (`server/storage/mvcc/metrics.go`,
//! `metrics_txn.go`, `server/lease/metrics.go` and
//! `server/etcdserver/metrics.go`) and of the library it has for gRPC
//! (`server_metrics.go` in go-grpc-middleware, all Apache-2.0).
//! `cave_etcd_watch_lag_revisions` has no like there.
//!
//! No key, no user and no address of a client is in a label.

use crate::store::KvStore;
use axum::body::{Body, Bytes, HttpBody};
use axum::extract::{Request, State};
use axum::http::HeaderMap;
use axum::middleware::Next;
use axum::response::Response;
use dashmap::DashMap;
use http_body::{Frame, SizeHint};
use prometheus_client::collector::Collector;
use prometheus_client::encoding::{DescriptorEncoder, EncodeLabelSet, EncodeMetric};
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::{ConstGauge, Gauge};
use prometheus_client::registry::Registry;
use std::fmt;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Arc;
use std::task::{ready, Context, Poll};

/// What a store counts.
#[derive(Debug, Default)]
pub(crate) struct Numbers {
    ranges: Counter,
    puts: Counter,
    deletes: Counter,
    txns: Counter,
    /// The keys and the values of all puts.
    put_bytes: Gauge,
    events: Counter,
    pub granted: Counter,
    pub renewed: Counter,
    /// Those whose time is over are among them.
    pub revoked: Counter,
    pub expired: Counter,
    streams: Gauge,
    watchers: Gauge,
    /// For each stream of watches that has not sent everything yet, the first
    /// revision that is missing.
    unsent: DashMap<u64, u64>,
    last_stream: AtomicU64,
    grpc: Grpc,
}

/// The operations of one request (`metricsTxnWrite`).
#[derive(Debug, Default)]
pub(crate) struct Operations {
    pub ranges: u64,
    pub puts: u64,
    pub deletes: u64,
    pub put_bytes: usize,
}

impl Numbers {
    pub fn add(&self, done: &Operations) {
        if done.ranges + done.puts + done.deletes > 1 {
            self.txns.inc();
        }
        self.ranges.inc_by(done.ranges);
        self.puts.inc_by(done.puts);
        self.deletes.inc_by(done.deletes);
        self.put_bytes.inc_by(done.put_bytes as i64);
    }

    pub fn range(&self) {
        self.ranges.inc();
    }

    /// A stream of watches begins.
    pub fn stream(self: &Arc<Self>) -> Stream {
        self.streams.inc();
        Stream {
            id: self.last_stream.fetch_add(1, Relaxed),
            numbers: self.clone(),
            watchers: 0,
        }
    }
}

/// A stream of watches. It has ended when this is dropped.
pub(crate) struct Stream {
    id: u64,
    numbers: Arc<Numbers>,
    watchers: i64,
}

impl Stream {
    /// It has so many watches now.
    pub fn has(&mut self, watchers: usize) {
        let watchers = watchers as i64;
        self.numbers.watchers.inc_by(watchers - self.watchers);
        self.watchers = watchers;
    }

    /// The client is about to get `events`, and those from `revision` on are
    /// missing until it has taken them.
    pub fn sends(&self, revision: u64, events: usize) {
        self.numbers.unsent.insert(self.id, revision);
        self.numbers.events.inc_by(events as u64);
    }

    pub fn has_sent(&self) {
        self.numbers.unsent.remove(&self.id);
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.has(0);
        self.has_sent();
        self.numbers.streams.dec();
    }
}

/// Hands out the numbers of `store`.
pub fn register(store: &Arc<KvStore>, registry: &mut Registry) {
    let numbers = store.numbers();
    registry.register(
        "etcd_mvcc_range",
        "Total number of ranges seen by this member",
        numbers.ranges.clone(),
    );
    registry.register(
        "etcd_mvcc_put",
        "Total number of puts seen by this member",
        numbers.puts.clone(),
    );
    registry.register(
        "etcd_mvcc_delete",
        "Total number of deletes seen by this member",
        numbers.deletes.clone(),
    );
    registry.register(
        "etcd_mvcc_txn",
        "Total number of txns seen by this member",
        numbers.txns.clone(),
    );
    registry.register(
        "etcd_debugging_mvcc_total_put_size_in_bytes",
        "The total size of put kv pairs seen by this member",
        numbers.put_bytes.clone(),
    );
    registry.register(
        "etcd_debugging_mvcc_events",
        "Total number of events sent by this member",
        numbers.events.clone(),
    );
    registry.register(
        "etcd_debugging_lease_granted",
        "The total number of granted leases",
        numbers.granted.clone(),
    );
    registry.register(
        "etcd_debugging_lease_renewed",
        "The number of renewed leases seen by the leader",
        numbers.renewed.clone(),
    );
    registry.register(
        "etcd_debugging_lease_revoked",
        "The total number of revoked leases",
        numbers.revoked.clone(),
    );
    registry.register(
        "etcd_debugging_server_lease_expired",
        "The total number of expired leases",
        numbers.expired.clone(),
    );
    registry.register(
        "etcd_debugging_mvcc_watch_stream_total",
        "Total number of watch streams",
        numbers.streams.clone(),
    );
    registry.register(
        "etcd_debugging_mvcc_watcher_total",
        "Total number of watchers",
        numbers.watchers.clone(),
    );
    registry.register(
        "grpc_server_started",
        "Total number of RPCs started on the server",
        numbers.grpc.started.clone(),
    );
    registry.register(
        "grpc_server_handled",
        "Total number of RPCs completed on the server, regardless of success or failure",
        numbers.grpc.handled.clone(),
    );
    registry.register_collector(Box::new(Now(store.clone())));
}

/// What the store is like when somebody asks.
struct Now(Arc<KvStore>);

impl fmt::Debug for Now {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the store of member {:x}", self.0.local_member_id())
    }
}

impl Collector for Now {
    fn encode(&self, mut encoder: DescriptorEncoder) -> fmt::Result {
        let store = &self.0;
        let (keys, revision, compacted) = {
            let kept = store.keys();
            (kept.count(), kept.revision, kept.compacted)
        };
        let bytes = store.db_size() as i64;
        let unsent = store.numbers().unsent.iter().map(|first| *first).min();
        let lag = unsent.map_or(0, |first| (revision + 1).saturating_sub(first));
        // Without a compaction it is -1 there.
        let compacted = if compacted == 0 { -1 } else { compacted as i64 };
        for (name, help, value) in [
            (
                "etcd_debugging_mvcc_keys_total",
                "Total number of keys.",
                keys as i64,
            ),
            (
                "etcd_debugging_mvcc_current_revision",
                "The current revision of store.",
                revision as i64,
            ),
            (
                "etcd_debugging_mvcc_compact_revision",
                "The revision of the last compaction in store.",
                compacted,
            ),
            (
                "etcd_mvcc_db_total_size_in_bytes",
                "Total size of the underlying database physically allocated in bytes.",
                bytes,
            ),
            (
                "etcd_mvcc_db_total_size_in_use_in_bytes",
                "Total size of the underlying database logically in use in bytes.",
                bytes,
            ),
            (
                "cave_etcd_watch_lag_revisions",
                "How many revisions the slowest client of a watch has not taken yet.",
                lag as i64,
            ),
        ] {
            let value = ConstGauge::new(value);
            value.encode(encoder.encode_descriptor(name, help, None, value.metric_type())?)?;
        }
        let id = format!("{:x}", store.local_member_id());
        for (name, help, label, value) in [
            (
                "etcd_server_id",
                "Server or member ID in hexadecimal format. 1 for 'server_id' label with current \
                 ID.",
                "server_id",
                id,
            ),
            (
                "etcd_server_version",
                "Which version is running. 1 for 'server_version' label with current version.",
                "server_version",
                store.version().etcdserver,
            ),
        ] {
            let one = ConstGauge::new(1i64);
            let mut family = encoder.encode_descriptor(name, help, None, one.metric_type())?;
            one.encode(family.encode_family(&[(label, value)])?)?;
        }
        Ok(())
    }
}

// ── gRPC ─────────────────────────────────────────────────────────────────────

/// The calls that are no streams. One that is in no list here does not count:
/// a client can ask for any name.
const UNARY: &[(&str, &[&str])] = &[
    (
        "etcdserverpb.KV",
        &["Range", "Put", "DeleteRange", "Txn", "Compact"],
    ),
    (
        "etcdserverpb.Lease",
        &[
            "LeaseGrant",
            "LeaseRevoke",
            "LeaseTimeToLive",
            "LeaseLeases",
        ],
    ),
    (
        "etcdserverpb.Cluster",
        &[
            "MemberAdd",
            "MemberRemove",
            "MemberUpdate",
            "MemberList",
            "MemberPromote",
        ],
    ),
    (
        "etcdserverpb.Maintenance",
        &[
            "Alarm",
            "Status",
            "Defragment",
            "Hash",
            "HashKV",
            "MoveLeader",
            "Downgrade",
        ],
    ),
    (
        "etcdserverpb.Auth",
        &[
            "AuthEnable",
            "AuthDisable",
            "AuthStatus",
            "Authenticate",
            "UserAdd",
            "UserGet",
            "UserList",
            "UserDelete",
            "UserChangePassword",
            "UserGrantRole",
            "UserRevokeRole",
            "RoleAdd",
            "RoleGet",
            "RoleList",
            "RoleDelete",
            "RoleGrantPermission",
            "RoleRevokePermission",
        ],
    ),
];
const STREAMS: &[(&str, &str, &str)] = &[
    ("etcdserverpb.KV", "RangeStream", "server_stream"),
    ("etcdserverpb.Watch", "Watch", "bidi_stream"),
    ("etcdserverpb.Lease", "LeaseKeepAlive", "bidi_stream"),
    ("etcdserverpb.Maintenance", "Snapshot", "server_stream"),
];

/// The names of the codes in Go, by their number (`codes/code_string.go`).
const CODES: [&str; 17] = [
    "OK",
    "Canceled",
    "Unknown",
    "InvalidArgument",
    "DeadlineExceeded",
    "NotFound",
    "AlreadyExists",
    "PermissionDenied",
    "ResourceExhausted",
    "FailedPrecondition",
    "Aborted",
    "OutOfRange",
    "Unimplemented",
    "Internal",
    "Unavailable",
    "DataLoss",
    "Unauthenticated",
];
const CANCELED: &str = CODES[1];
const UNKNOWN: &str = CODES[2];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, EncodeLabelSet)]
struct Method {
    grpc_type: &'static str,
    grpc_service: &'static str,
    grpc_method: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, EncodeLabelSet)]
struct Handled {
    grpc_type: &'static str,
    grpc_service: &'static str,
    grpc_method: &'static str,
    grpc_code: &'static str,
}

impl Method {
    /// The one in a path, `/etcdserverpb.KV/Range`.
    fn of(path: &str) -> Option<Self> {
        let (service, method) = path.strip_prefix('/')?.split_once('/')?;
        let stream = STREAMS
            .iter()
            .find(|(of, name, _)| (*of, *name) == (service, method));
        if let Some(&(grpc_service, grpc_method, grpc_type)) = stream {
            return Some(Self {
                grpc_type,
                grpc_service,
                grpc_method,
            });
        }
        let (grpc_service, methods) = UNARY.iter().find(|(of, _)| *of == service)?;
        Some(Self {
            grpc_type: "unary",
            grpc_service,
            grpc_method: methods.iter().find(|name| **name == method)?,
        })
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Grpc {
    started: Family<Method, Counter>,
    handled: Family<Handled, Counter>,
}

/// Counts the calls of the gRPC services.
pub(crate) async fn count(
    State(store): State<Arc<KvStore>>,
    request: Request,
    next: Next,
) -> Response {
    let Some(method) = Method::of(request.uri().path()) else {
        return next.run(request).await;
    };
    let grpc = &store.numbers().grpc;
    grpc.started.get_or_create(&method).inc();
    let mut call = Call {
        handled: grpc.handled.clone(),
        method,
        code: Some(CANCELED),
    };
    let (parts, body) = next.run(request).await.into_parts();
    // An answer without a message has the status among its headers.
    if let Some(code) = code_in(&parts.headers) {
        call.code = Some(code);
        drop(call);
        return Response::from_parts(parts, body);
    }
    Response::from_parts(parts, Body::new(Counted { body, call }))
}

fn code_in(headers: &HeaderMap) -> Option<&'static str> {
    let status = headers.get("grpc-status")?.to_str().ok();
    let number = status.and_then(|status| status.parse::<usize>().ok());
    let code = number.and_then(|number| CODES.get(number));
    Some(code.copied().unwrap_or(UNKNOWN))
}

/// A call that goes on. It counts when it is dropped.
struct Call {
    handled: Family<Handled, Counter>,
    method: Method,
    /// As it is if it ends now: until there is a status, the client has gone.
    code: Option<&'static str>,
}

impl Drop for Call {
    fn drop(&mut self) {
        let Method {
            grpc_type,
            grpc_service,
            grpc_method,
        } = self.method;
        let Some(grpc_code) = self.code.take() else {
            return;
        };
        let handled = Handled {
            grpc_type,
            grpc_service,
            grpc_method,
            grpc_code,
        };
        self.handled.get_or_create(&handled).inc();
    }
}

/// The answer to a call, which has its status at the end.
struct Counted {
    body: Body,
    call: Call,
}

impl HttpBody for Counted {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        let frame = ready!(Pin::new(&mut self.body).poll_frame(context));
        match &frame {
            Some(Ok(frame)) => {
                if let Some(code) = frame.trailers_ref().and_then(code_in) {
                    self.call.code = Some(code);
                }
            }
            Some(Err(_)) => self.call.code = Some(UNKNOWN),
            None => {}
        }
        Poll::Ready(frame)
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_method_is_one_of_the_services() {
        let of = |path| Method::of(path).map(|method| method.grpc_type);
        assert_eq!(of("/etcdserverpb.KV/Range"), Some("unary"));
        assert_eq!(of("/etcdserverpb.Watch/Watch"), Some("bidi_stream"));
        for path in [
            "/etcdserverpb.KV/Anything",
            "/etcdserverpb.KV/Range/",
            "/etcdserverpb.Lease/Range",
            "/Range",
            "",
        ] {
            assert_eq!(of(path), None, "{path}");
        }
    }
}
