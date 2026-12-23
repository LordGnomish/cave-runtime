// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! REST API routes — etcd v3 API compatible.
//!
//! Each route is in [`routes`] with the rule for who may use it, and
//! [`create_router`] puts that rule in front of its handler.

use crate::auth::{Caller, Judge};
use crate::b64;
use crate::error::{EtcdError, EtcdResult};
use crate::models::*;
use crate::raft_bridge::{RaftBridgeError, SharedRaftBridge};
use crate::store::{KvStore, Writer};
use axum::{
    extract::{FromRequestParts, Query, Request, State},
    http::{header, request::Parts, HeaderValue, Method, StatusCode},
    middleware::{from_fn_with_state, Next},
    response::sse::{Event, Sse},
    response::{IntoResponse, Response},
    routing::{get, post, MethodRouter},
    Extension, Json, Router,
};
use std::convert::Infallible;
use std::sync::Arc;
use tokio::sync::{broadcast, mpsc};
use tokio_stream::wrappers::UnboundedReceiverStream;

// ── Routes and who may use them ────────────────────────────────────────────

/// Who may use a route once authentication is enabled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rule {
    /// Everyone.
    Open,
    /// Every user.
    SignedIn,
    /// Users with the root role.
    Root,
    /// It depends on what is asked for: the handler has to decide. Nobody gets
    /// that far without having signed in.
    Request,
}

impl std::fmt::Display for Rule {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Open => "open",
            Self::SignedIn => "signed in",
            Self::Root => "root",
            Self::Request => "by request",
        })
    }
}

type Route = (&'static str, Method, Rule, MethodRouter<Arc<KvStore>>);

#[rustfmt::skip]
fn routes() -> Vec<Route> {
    use Rule::{Open, Root, SignedIn};
    // Not to be mixed up with the request of axum.
    use Rule::Request as ByRequest;
    const GET: Method = Method::GET;
    const POST: Method = Method::POST;
    vec![
        // server
        ("/api/etcd/health", GET, Open, get(health)),
        ("/api/etcd/status", GET, Root, get(status)),
        // kv
        ("/api/etcd/v3/kv/range", POST, ByRequest, post(kv_range)),
        ("/api/etcd/v3/kv/put", POST, ByRequest, post(kv_put)),
        ("/api/etcd/v3/kv/deleterange", POST, ByRequest, post(kv_delete_range)),
        ("/api/etcd/v3/kv/txn", POST, ByRequest, post(kv_txn)),
        ("/api/etcd/v3/kv/compaction", POST, Root, post(kv_compaction)),
        // watch
        ("/api/etcd/v3/watch", POST, ByRequest, post(watch_create)),
        ("/api/etcd/v3/watch/stream", GET, ByRequest, get(watch_stream)),
        // lease
        ("/api/etcd/v3/lease/grant", POST, SignedIn, post(lease_grant)),
        ("/api/etcd/v3/lease/revoke", POST, ByRequest, post(lease_revoke)),
        ("/api/etcd/v3/lease/keepalive", POST, ByRequest, post(lease_keepalive)),
        ("/api/etcd/v3/lease/timetolive", POST, ByRequest, post(lease_timetolive)),
        ("/api/etcd/v3/lease/leases", GET, ByRequest, get(lease_leases)),
        // auth
        ("/api/etcd/v3/auth/enable", POST, Root, post(auth_enable)),
        ("/api/etcd/v3/auth/disable", POST, Root, post(auth_disable)),
        ("/api/etcd/v3/auth/authenticate", POST, Open, post(auth_authenticate)),
        ("/api/etcd/v3/auth/user/add", POST, Root, post(auth_user_add)),
        ("/api/etcd/v3/auth/user/delete", POST, Root, post(auth_user_delete)),
        ("/api/etcd/v3/auth/user/get", POST, ByRequest, post(auth_user_get)),
        ("/api/etcd/v3/auth/user/list", POST, Root, post(auth_user_list)),
        ("/api/etcd/v3/auth/user/changepw", POST, Root, post(auth_user_changepw)),
        ("/api/etcd/v3/auth/user/grant", POST, Root, post(auth_user_grant_role)),
        ("/api/etcd/v3/auth/user/revoke", POST, Root, post(auth_user_revoke_role)),
        ("/api/etcd/v3/auth/role/add", POST, Root, post(auth_role_add)),
        ("/api/etcd/v3/auth/role/delete", POST, Root, post(auth_role_delete)),
        ("/api/etcd/v3/auth/role/get", POST, ByRequest, post(auth_role_get)),
        ("/api/etcd/v3/auth/role/list", POST, Root, post(auth_role_list)),
        ("/api/etcd/v3/auth/role/grant", POST, Root, post(auth_role_grant_permission)),
        ("/api/etcd/v3/auth/role/revoke", POST, Root, post(auth_role_revoke_permission)),
        // maintenance
        ("/api/etcd/v3/maintenance/status", POST, Root, post(maintenance_status)),
        ("/api/etcd/v3/maintenance/alarm", POST, ByRequest, post(maintenance_alarm)),
        ("/api/etcd/v3/maintenance/defragment", POST, Root, post(maintenance_defragment)),
        ("/api/etcd/v3/maintenance/hash", POST, Root, post(maintenance_hash)),
        ("/api/etcd/v3/maintenance/snapshot", POST, Root, post(maintenance_snapshot)),
        // cluster
        ("/api/etcd/v3/cluster/member/add", POST, Root, post(cluster_member_add)),
        ("/api/etcd/v3/cluster/member/remove", POST, Root, post(cluster_member_remove)),
        ("/api/etcd/v3/cluster/member/update", POST, Root, post(cluster_member_update)),
        ("/api/etcd/v3/cluster/member/list", POST, SignedIn, post(cluster_member_list)),
        ("/api/etcd/v3/cluster/member/promote", POST, Root, post(cluster_member_promote)),
        ("/api/etcd/v3/cluster/joint/enter", POST, Root, post(cluster_joint_enter)),
        ("/api/etcd/v3/cluster/joint/leave", POST, Root, post(cluster_joint_leave)),
        // maintenance
        ("/api/etcd/v3/maintenance/snapshot/stream", POST, Root, post(maintenance_snapshot_stream)),
        // version
        ("/api/etcd/v3/version", GET, Open, get(version)),
        // server
        ("/api/etcd/parity", GET, Open, get(parity)),
    ]
}

/// Method, path and rule of every route.
pub fn decisions() -> Vec<(Method, &'static str, Rule)> {
    let routes = routes().into_iter();
    routes
        .map(|(path, method, rule, _)| (method, path, rule))
        .collect()
}

/// Mount the etcd routes against a shared `KvStore`. Single-node
/// deployments call this directly; multi-node deployments wrap the
/// router with a `RaftBridge` extension via
/// [`create_router_with_bridge`] so write handlers consult the Raft
/// leader before mutating local state.
pub fn create_router(state: Arc<KvStore>) -> Router {
    let mut router = Router::new();
    for (path, _, rule, handler) in routes() {
        let ask = from_fn_with_state((state.clone(), rule), ask);
        router = router.route(path, handler.route_layer(ask));
    }
    router.with_state(state)
}

/// Asks what can be asked before the request is read. The handler asks again
/// when it does what is asked for, because its body may come much later.
async fn ask(
    State((store, rule)): State<(Arc<KvStore>, Rule)>,
    caller: Caller,
    request: Request,
    next: Next,
) -> Response {
    if rule == Rule::Open {
        return next.run(request).await;
    }
    let decide = |judge: &Judge| match rule {
        Rule::Root => judge.root(),
        _ => judge.signed_in(),
    };
    match store.read_as(&caller, decide, |_| Ok(())) {
        Ok(()) => next.run(request).await,
        Err(e) => ApiError::from(e).into_response(),
    }
}

/// The token of a request, under the names etcd's gateway takes it:
/// `Grpc-Metadata-Token` becomes `token`, which `AuthInfoFromCtx` looks for
/// before `authorization`. A `Bearer` in front of it is not needed.
impl<S: Send + Sync> FromRequestParts<S> for Caller {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Infallible> {
        let token = parts
            .headers
            .get("grpc-metadata-token")
            .or_else(|| parts.headers.get(header::AUTHORIZATION));
        // What is no text is no token either, but it is there.
        let token = token.map(|value| value.to_str().unwrap_or_default());
        Ok(Caller::Client(token.map(|token| {
            token.strip_prefix("Bearer ").unwrap_or(token).to_string()
        })))
    }
}

/// An error as a client sees it: what etcd's gateway answers with where etcd
/// has this error, `{"code": 7, "message": "etcdserver: permission denied"}`,
/// and a status with a text otherwise.
#[derive(Debug)]
struct ApiError {
    error: EtcdError,
    /// The status for an error that etcd has no code for.
    otherwise: StatusCode,
}

impl From<EtcdError> for ApiError {
    fn from(error: EtcdError) -> Self {
        let otherwise = match error {
            EtcdError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
            EtcdError::MemberNotFound(_) | EtcdError::WatchNotFound(_) => StatusCode::NOT_FOUND,
            _ => StatusCode::BAD_REQUEST,
        };
        Self { error, otherwise }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let Some((code, message)) = self.error.grpc() else {
            return (self.otherwise, self.error.to_string()).into_response();
        };
        let status = StatusCode::from_u16(code.http_status()).unwrap_or(self.otherwise);
        let body = Json(serde_json::json!({ "code": code as u8, "message": message }));
        let mut response = (status, body).into_response();
        if status == StatusCode::UNAUTHORIZED {
            let headers = response.headers_mut();
            headers.insert(header::WWW_AUTHENTICATE, HeaderValue::from_static(message));
        }
        response
    }
}

type Answer<T> = Result<Json<T>, ApiError>;

fn answer<T>(result: EtcdResult<T>) -> Answer<T> {
    result.map(Json).map_err(ApiError::from)
}

/// Variant that injects a `SharedRaftBridge` extension. Write handlers
/// pick it up via `Option<Extension<SharedRaftBridge>>`; when absent
/// the handlers fall through to the existing direct-write path so
/// single-node deployments are unchanged.
pub fn create_router_with_bridge(state: Arc<KvStore>, bridge: Option<SharedRaftBridge>) -> Router {
    let router = create_router(state);
    match bridge {
        Some(b) => router.layer(Extension(b)),
        None => router,
    }
}

// ── Parity ────────────────────────────────────────────────────────────────────

async fn parity() -> Json<serde_json::Value> {
    match crate::calculate_parity() {
        Ok(report) => Json(serde_json::to_value(&report).unwrap_or_default()),
        Err(e) => Json(serde_json::json!({ "error": e })),
    }
}

// ── Bytes as base-64 text ──────────────────────────────────────────────────

/// How the bytes of one request are written. etcd's JSON has base-64 text; plain
/// text is taken too where a request has nothing but that.
#[derive(Default)]
struct Reading {
    base64: bool,
    plain: bool,
}

const NOT_BASE64: &str = "the key and the range_end of a permission are base-64 text";
const NOT_TEXT: &str = "the key of a permission for one key is text in UTF-8";
const HALF_BASE64: &str =
    "some bytes of the request are base-64 text and some are not: write all of them in base-64";

impl Reading {
    fn bytes(&mut self, text: &str) -> Vec<u8> {
        // Nothing is the same in both.
        if text.is_empty() {
            return Vec::new();
        }
        let bytes = b64::decode_strict(text);
        self.base64 |= bytes.is_some();
        self.plain |= bytes.is_none();
        bytes.unwrap_or_else(|| text.as_bytes().to_vec())
    }

    fn text(&mut self, text: &str) -> String {
        String::from_utf8_lossy(&self.bytes(text)).into_owned()
    }

    /// The key and the end of a range. Without an end it is one key.
    fn range(&mut self, key: &str, end: &Option<String>) -> (String, Option<String>) {
        let Some(end) = end.as_ref().filter(|end| !end.is_empty()) else {
            return (self.text(key), None);
        };
        let (key, end) = (self.bytes(key), self.bytes(end));
        let (start, end) = (first_text_from(key), first_text_from(end));
        match start {
            Some(start) => (start, Some(end.unwrap_or_else(|| "\0".to_string()))),
            // No text is behind that: a range that ends where it starts.
            None => (char::MAX.to_string(), Some(char::MAX.to_string())),
        }
    }
}

/// Decodes a request, which has to be written in one way.
fn read<T>(req: T, decode: impl FnOnce(&mut Reading, T) -> T) -> EtcdResult<T> {
    let mut reading = Reading::default();
    let req = decode(&mut reading, req);
    if reading.base64 && reading.plain {
        return Err(EtcdError::InvalidBytes(HALF_BASE64));
    }
    Ok(req)
}

/// The key and the end of a permission, in base-64 only: read in another way it
/// would be for other keys than it says.
fn read_permission(key: &str, end: &Option<String>) -> EtcdResult<(String, Option<String>)> {
    let mut reading = Reading::default();
    let (text, end) = reading.range(key, end);
    if reading.plain {
        return Err(EtcdError::InvalidBytes(NOT_BASE64));
    }
    // There can be no such key here, and the text in its place is another one.
    if end.is_none() && b64::decode(key) != text.as_bytes() {
        return Err(EtcdError::InvalidBytes(NOT_TEXT));
    }
    Ok((text, end))
}

/// The key and the end of a permission in a client's own bytes. They are kept
/// as text, so what is none is refused: there would be a permission for more
/// or for less than was asked for.
pub(crate) fn text_permission(key: Vec<u8>, end: Vec<u8>) -> EtcdResult<(String, Option<String>)> {
    const NOT_TEXT: &str = "the key and the range_end of a permission are text in UTF-8";
    let text = |bytes| String::from_utf8(bytes).map_err(|_| EtcdError::InvalidBytes(NOT_TEXT));
    let (key, end) = (text(key)?, text(end)?);
    Ok((key, Some(end).filter(|end| !end.is_empty())))
}

/// Decode base64 keys/values in PutRequest (etcd v3 API compat).
fn decode_put_request(reading: &mut Reading, mut req: PutRequest) -> PutRequest {
    req.key = reading.text(&req.key);
    req.value = reading.text(&req.value);
    req
}

/// Decode base64 key in RangeRequest.
fn decode_range_request(reading: &mut Reading, mut req: RangeRequest) -> RangeRequest {
    (req.key, req.range_end) = reading.range(&req.key, &req.range_end);
    req
}

/// Decode base64 key in DeleteRangeRequest.
fn decode_delete_request(reading: &mut Reading, mut req: DeleteRangeRequest) -> DeleteRangeRequest {
    (req.key, req.range_end) = reading.range(&req.key, &req.range_end);
    req
}

/// Decode base64 key in WatchCreateRequest.
fn decode_watch_request(reading: &mut Reading, mut req: WatchCreateRequest) -> WatchCreateRequest {
    (req.key, req.range_end) = reading.range(&req.key, &req.range_end);
    if req.key.is_empty() {
        // "\x00 is the smallest key" (watch.go).
        req.key.push('\0');
    }
    req
}

/// Where a range starts or ends, as text.
///
/// Keys are text in this store, and the limits of a range need not be: the end
/// of the prefix `п` (`d0 bf`) is `d0 c0`. The first text that does not sort
/// before those bytes limits the same range, because UTF-8 sorts the way its
/// characters do. `None` where every text sorts before them.
fn first_text_from(limit: Vec<u8>) -> Option<String> {
    let error = match String::from_utf8(limit) {
        Ok(text) => return Some(text),
        Err(error) => error,
    };
    let (text, rest) = error.as_bytes().split_at(error.utf8_error().valid_up_to());
    let mut text = String::from_utf8_lossy(text).into_owned();
    let mut next = first_char_after(rest);
    loop {
        if let Some(next) = next {
            text.push(next);
            return Some(text);
        }
        // Nothing with this beginning sorts after it; a later beginning does.
        next = (text.pop()?..=char::MAX).nth(1);
    }
}

/// The first character whose UTF-8 sorts after `bytes`.
fn first_char_after(bytes: &[u8]) -> Option<char> {
    // The nth character: the numbers of the surrogates are none.
    let nth = |n: u32| char::from_u32(if n < 0xd800 { n } else { n + 0x800 });
    let (mut low, mut high) = (0, char::MAX as u32 + 1 - 0x800);
    while low < high {
        let middle = (low + high) / 2;
        if nth(middle).is_some_and(|c| c.encode_utf8(&mut [0; 4]).as_bytes() > bytes) {
            high = middle;
        } else {
            low = middle + 1;
        }
    }
    nth(low)
}

/// Encode KeyValue fields to base64 for response.
fn encode_kv(kv: &mut KeyValue) {
    kv.key = b64::encode(&kv.key).into_bytes();
    kv.value = b64::encode(&kv.value).into_bytes();
}

/// Decode base64 in a transaction, and in those within.
fn decode_txn_request(reading: &mut Reading, mut req: TxnRequest) -> TxnRequest {
    for compare in &mut req.compare {
        (compare.key, compare.range_end) = reading.range(&compare.key, &compare.range_end);
        compare.value = compare.value.as_deref().map(|value| reading.text(value));
    }
    let mut decode = |ops: Vec<RequestOp>| {
        let ops = ops.into_iter();
        ops.map(|op| decode_request_op(reading, op)).collect()
    };
    req.success = decode(req.success);
    req.failure = decode(req.failure);
    req
}

fn decode_request_op(reading: &mut Reading, op: RequestOp) -> RequestOp {
    match op {
        RequestOp::Put(req) => RequestOp::Put(decode_put_request(reading, req)),
        RequestOp::Range(req) => RequestOp::Range(decode_range_request(reading, req)),
        RequestOp::DeleteRange(req) => RequestOp::DeleteRange(decode_delete_request(reading, req)),
        RequestOp::Txn(req) => RequestOp::Txn(decode_txn_request(reading, req)),
    }
}

/// Encode the keys of a permission, which are text here.
fn encode_permission(mut perm: Permission) -> Permission {
    perm.key = b64::encode(perm.key.as_bytes());
    perm.range_end = perm.range_end.map(|end| b64::encode(end.as_bytes()));
    perm
}

// ── Health / Status ────────────────────────────────────────────────────────

async fn health() -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "module": "cave-etcd",
        "status": "ok",
        "upstream": "etcd",
        "api_version": "v3"
    }))
}

async fn status(State(store): State<Arc<KvStore>>, caller: Caller) -> Answer<serde_json::Value> {
    let look = |store: &KvStore| Ok(store.status());
    answer(store.read_as(&caller, |judge| judge.root(), look))
}

// ── KV ─────────────────────────────────────────────────────────────────────

async fn kv_range(
    State(store): State<Arc<KvStore>>,
    caller: Caller,
    Json(req): Json<RangeRequest>,
) -> Result<Response, ApiError> {
    let req = read(req, decode_range_request)?;
    let range = |store: &KvStore| store.range(&req);
    match store.read_as(&caller, |judge| judge.range(&req), range) {
        Ok(mut resp) => {
            resp.kvs.iter_mut().for_each(encode_kv);
            Ok(Json(resp).into_response())
        }
        Err(e) => Err(e.into()),
    }
}

/// Why the bridge has not carried a write out.
fn not_proposed(error: RaftBridgeError) -> Response {
    match error {
        RaftBridgeError::NotLeader { leader_url } => {
            // 503 with a Location: header so etcd clients can
            // retry against the leader without re-issuing a DNS
            // lookup.
            let leader = leader_url.as_deref().unwrap_or("unknown");
            let message = format!("not leader; leader_url={leader}");
            let mut r = (StatusCode::SERVICE_UNAVAILABLE, message).into_response();
            if let Some(Ok(url)) = leader_url.map(HeaderValue::try_from) {
                r.headers_mut().insert(header::LOCATION, url);
            }
            r
        }
        RaftBridgeError::Timeout => {
            let message = "timed out waiting for raft commit+apply";
            (StatusCode::GATEWAY_TIMEOUT, message).into_response()
        }
        RaftBridgeError::Internal(message) => {
            (StatusCode::INTERNAL_SERVER_ERROR, message).into_response()
        }
    }
}

/// A put, with the two flags of etcd that this server does not have.
#[derive(serde::Deserialize)]
struct PutBody {
    #[serde(flatten)]
    request: PutRequest,
    #[serde(default, alias = "ignoreValue")]
    ignore_value: bool,
    #[serde(default, alias = "ignoreLease")]
    ignore_lease: bool,
}

async fn kv_put(
    State(store): State<Arc<KvStore>>,
    bridge: Option<Extension<SharedRaftBridge>>,
    caller: Caller,
    Json(body): Json<PutBody>,
) -> Response {
    // They ask to keep the value or the lease the key has, and leave that field
    // out. To ignore them would be to drop what they ask to keep.
    if body.ignore_value || body.ignore_lease {
        let message = "ignore_value and ignore_lease are not supported";
        return (StatusCode::BAD_REQUEST, message).into_response();
    }
    let req = match read(body.request, decode_put_request) {
        Ok(req) => req,
        Err(e) => return ApiError::from(e).into_response(),
    };
    // Multi-node Raft mode: propose-and-wait through the bridge.
    // The apply daemon writes the key into the local KvStore on commit;
    // by the time the bridge returns Ok, this node has the entry.
    if let Some(Extension(b)) = bridge {
        let lease = |store: &KvStore| store.lease_is_there(req.lease.unwrap_or(0));
        if let Err(e) = store.read_as(&caller, |judge| judge.put(&req), lease) {
            return ApiError::from(e).into_response();
        }
        match b
            .propose_put(req.key.clone(), req.value.clone(), req.lease)
            .await
        {
            Ok(()) => {
                // The bridge has already applied through the daemon.
                // Re-read the row so the response carries the same
                // shape as the direct path (header.revision +
                // prev_kv encoded when available).
                let range = RangeRequest {
                    key: req.key.clone(),
                    range_end: None,
                    limit: None,
                    revision: None,
                    keys_only: false,
                    count_only: false,
                };
                let header = match store.range(&range) {
                    Ok(r) => r.header,
                    Err(_) => ResponseHeader::default(),
                };
                let resp = PutResponse {
                    header,
                    prev_kv: None,
                };
                return Json(resp).into_response();
            }
            Err(e) => return not_proposed(e),
        }
    }
    // Single-node mode (no bridge installed): direct apply.
    let put = |writer: &Writer| writer.put_checked(&req);
    let mut resp = match store.write_as(&caller, |judge| judge.put(&req), put) {
        Ok(resp) => resp,
        Err(e) => return ApiError::from(e).into_response(),
    };
    if let Some(ref mut kv) = resp.prev_kv {
        encode_kv(kv);
    }
    Json(resp).into_response()
}

async fn kv_delete_range(
    State(store): State<Arc<KvStore>>,
    bridge: Option<Extension<SharedRaftBridge>>,
    caller: Caller,
    Json(req): Json<DeleteRangeRequest>,
) -> Response {
    let req = match read(req, decode_delete_request) {
        Ok(req) => req,
        Err(e) => return ApiError::from(e).into_response(),
    };
    let decide = |judge: &Judge| judge.delete_range(&req);
    // Multi-node Raft mode: propose-and-wait through the bridge.
    if let Some(Extension(b)) = bridge {
        if let Err(e) = store.read_as(&caller, decide, |_| Ok(())) {
            return ApiError::from(e).into_response();
        }
        match b
            .propose_delete(req.key.clone(), req.range_end.clone())
            .await
        {
            Ok(()) => {
                // The bridge has already applied through the daemon;
                // return an empty response shaped like the direct
                // path so clients see header.revision and an empty
                // prev_kvs slice.
                let resp = DeleteRangeResponse {
                    header: ResponseHeader::default(),
                    deleted: 0,
                    prev_kvs: Vec::new(),
                };
                return Json(resp).into_response();
            }
            Err(e) => return not_proposed(e),
        }
    }
    // Single-node mode: direct apply.
    let delete = |writer: &Writer| Ok(writer.delete_range(&req));
    let mut resp = match store.write_as(&caller, decide, delete) {
        Ok(resp) => resp,
        Err(e) => return ApiError::from(e).into_response(),
    };
    for kv in &mut resp.prev_kvs {
        encode_kv(kv);
    }
    Json(resp).into_response()
}

async fn kv_txn(
    State(store): State<Arc<KvStore>>,
    caller: Caller,
    Json(req): Json<TxnRequest>,
) -> Answer<TxnResponse> {
    let req = read(req, decode_txn_request)?;
    let txn = |writer: &Writer| writer.txn_checked(&req);
    answer(store.write_as(&caller, |judge| judge.txn(&req), txn))
}

async fn kv_compaction(
    State(store): State<Arc<KvStore>>,
    caller: Caller,
    Json(req): Json<CompactionRequest>,
) -> Answer<CompactionResponse> {
    let compact = |writer: &Writer| writer.store().compaction_checked(&req);
    answer(store.write_as(&caller, |judge| judge.root(), compact))
}

// ── Watch ──────────────────────────────────────────────────────────────────

async fn watch_create(
    State(store): State<Arc<KvStore>>,
    caller: Caller,
    Json(req): Json<WatchCreateRequest>,
) -> Answer<WatchResponse> {
    let req = read(req, decode_watch_request)?;
    let end = req.range_end.as_deref().map(str::as_bytes);
    let create = |writer: &Writer| Ok(writer.store().watch_create(&req));
    let decide = |judge: &Judge| judge.read(req.key.as_bytes(), end);
    answer(store.write_as(&caller, decide, create))
}

#[derive(serde::Deserialize, Default)]
struct WatchStreamQuery {
    watch_id: Option<i64>,
}

/// The events of a watch, those there have been since it starts included;
/// without a number, every event from now on.
///
/// etcd asks for the permission when a watch is made. Here a watch is made and
/// read in two requests, so it is asked for in both, and again when users or
/// roles change: a watch that may not go on says why in an event `canceled`,
/// with the fields etcd has for it, and ends.
async fn watch_stream(
    State(store): State<Arc<KvStore>>,
    caller: Caller,
    Query(params): Query<WatchStreamQuery>,
) -> Result<Sse<UnboundedReceiverStream<Result<Event, Infallible>>>, ApiError> {
    let config = match params.watch_id {
        Some(id) => Some(
            store
                .get_watch_config(id)
                .ok_or(EtcdError::WatchNotFound(id))?,
        ),
        None => None,
    };
    let (key, end) = match &config {
        Some(config) => (config.key.as_slice(), config.range_end.as_deref()),
        None => (b"\0".as_slice(), Some(b"\0".as_slice())),
    };
    // Nothing is written meanwhile: no event is in both, and none is missed.
    let ((history, mut live), mut reader) = store.watch_as(&caller, key, end, |writer| {
        let start = config.as_ref().and_then(|c| Some((c, c.start_revision?)));
        let history = start.map(|(c, start)| writer.store().events_since(c, start));
        let history = history.unwrap_or(Ok(Vec::new()));
        (history, writer.store().subscribe())
    })?;

    let (tx, events) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let send = |event: WatchEvent| match Event::default().json_data(&event) {
            Ok(event) => tx.send(Ok(event)).is_ok(),
            Err(_) => true,
        };
        match history {
            Ok(history) => {
                for event in history {
                    if !send(event) {
                        return;
                    }
                }
            }
            Err(e) => {
                let _ = tx.send(Ok(canceled(params.watch_id, &e)));
                return;
            }
        }
        loop {
            let event = tokio::select! {
                biased;
                () = tx.closed() => return,
                () = reader.changed() => None,
                event = live.recv() => match event {
                    Ok(event) => Some(event),
                    Err(broadcast::error::RecvError::Closed) => return,
                    // Events are missing: to end it is to say so.
                    Err(broadcast::error::RecvError::Lagged(_)) => return,
                },
            };
            let decision = match event {
                None => reader.decide(&store),
                Some(_) => reader.may_go_on(&store),
            };
            if let Err(e) = decision {
                let _ = tx.send(Ok(canceled(params.watch_id, &e)));
                return;
            }
            let Some(mut event) = event else { continue };
            if let Some(config) = &config {
                if !KvStore::key_matches_watch(&event.kv.key, config) {
                    continue;
                }
                if !config.prev_kv {
                    event.prev_kv = None;
                }
            }
            if !send(event) {
                return;
            }
        }
    });

    Ok(Sse::new(UnboundedReceiverStream::new(events)))
}

/// The last event of a watch that may not go on, or starts too early.
fn canceled(watch_id: Option<i64>, error: &EtcdError) -> Event {
    let reason = match error.grpc() {
        Some((code, text)) => format!("rpc error: code = {} desc = {text}", code.name()),
        None => error.to_string(),
    };
    let mut data = serde_json::json!({
        "watch_id": watch_id,
        "canceled": true,
        "cancel_reason": reason,
    });
    if let EtcdError::RevisionCompacted { compacted, .. } = error {
        data["compact_revision"] = (*compacted).into();
    }
    Event::default().event("canceled").data(data.to_string())
}

// ── Lease ──────────────────────────────────────────────────────────────────

async fn lease_grant(
    State(store): State<Arc<KvStore>>,
    caller: Caller,
    Json(req): Json<LeaseGrantRequest>,
) -> Answer<LeaseGrantResponse> {
    let grant = |writer: &Writer| writer.lease_grant(&req);
    answer(store.write_as(&caller, |judge| judge.signed_in(), grant))
}

#[derive(serde::Deserialize)]
struct LeaseRevokeReq {
    #[serde(rename = "ID")]
    id: i64,
}

async fn lease_revoke(
    State(store): State<Arc<KvStore>>,
    caller: Caller,
    Json(req): Json<LeaseRevokeReq>,
) -> Answer<serde_json::Value> {
    let revoke = |writer: &Writer| writer.lease_revoke(req.id);
    let done = store.write_as(&caller, |judge| judge.write_lease(req.id), revoke);
    answer(done.map(|()| serde_json::json!({"header": {}})))
}

async fn lease_keepalive(
    State(store): State<Arc<KvStore>>,
    caller: Caller,
    Json(req): Json<LeaseKeepAliveRequest>,
) -> Answer<LeaseKeepAliveResponse> {
    let renew = |writer: &Writer| writer.store().lease_keepalive(&req);
    answer(store.write_as(&caller, |judge| judge.write_lease(req.id), renew))
}

async fn lease_timetolive(
    State(store): State<Arc<KvStore>>,
    caller: Caller,
    Json(req): Json<LeaseTTLRequest>,
) -> Answer<LeaseTTLResponse> {
    let look = |writer: &Writer| writer.store().lease_timetolive(&req);
    let decide = |judge: &Judge| judge.read_lease(req.id, req.keys);
    answer(store.write_as(&caller, decide, look))
}

async fn lease_leases(
    State(store): State<Arc<KvStore>>,
    caller: Caller,
) -> Answer<LeaseLeasesResponse> {
    let list = |writer: &Writer| Ok(writer.store().lease_leases());
    answer(store.write_as(&caller, |judge| judge.all_leases(), list))
}

// ── Auth ───────────────────────────────────────────────────────────────────

async fn auth_enable(
    State(store): State<Arc<KvStore>>,
    bridge: Option<Extension<SharedRaftBridge>>,
    caller: Caller,
) -> Answer<AuthEnableResponse> {
    if bridge.is_some() {
        store.read_as(&caller, |judge| judge.root(), |_| Ok(()))?;
        // The others would not know the users and answer everybody.
        return Err(EtcdError::AuthOfOneNode.into());
    }
    answer(store.auth_enable_as(&caller))
}

async fn auth_disable(
    State(store): State<Arc<KvStore>>,
    caller: Caller,
) -> Answer<AuthDisableResponse> {
    answer(store.auth_disable_as(&caller))
}

async fn auth_authenticate(
    State(store): State<Arc<KvStore>>,
    Json(req): Json<AuthenticateRequest>,
) -> Answer<AuthenticateResponse> {
    let name = req.name.clone();
    let sign_in = move |store: &KvStore| store.authenticate(&req);
    answer(store.with_password(&name, sign_in).await)
}

/// A password as a client gives it: `password`, which is required, or for a new
/// user the option that there is none.
#[derive(serde::Deserialize)]
struct PasswordBody {
    name: String,
    password: Option<String>,
    #[serde(default, alias = "hashedPassword")]
    hashed_password: String,
    #[serde(default)]
    options: Option<UserAddOptions>,
}

#[derive(serde::Deserialize)]
struct UserAddOptions {
    #[serde(default, alias = "noPassword")]
    no_password: bool,
}

impl PasswordBody {
    fn password(self) -> Result<(String, String), Response> {
        // Left out it would be the empty password.
        if !self.hashed_password.is_empty() {
            let message = "hashed_password is not supported";
            return Err((StatusCode::BAD_REQUEST, message).into_response());
        }
        let missing = || (StatusCode::UNPROCESSABLE_ENTITY, "missing field `password`");
        let password = self.password.ok_or_else(|| missing().into_response())?;
        Ok((self.name, password))
    }
}

async fn auth_user_add(
    State(store): State<Arc<KvStore>>,
    caller: Caller,
    Json(body): Json<PasswordBody>,
) -> Response {
    if body
        .options
        .as_ref()
        .is_some_and(|options| options.no_password)
    {
        let added = store.user_add_without_password_as(&caller, &body.name);
        return answer(added).into_response();
    }
    let (name, password) = match body.password() {
        Ok(given) => given,
        Err(refusal) => return refusal,
    };
    let req = AuthUserAddRequest {
        name: name.clone(),
        password,
    };
    let add = move |store: &KvStore| store.user_add_as(&caller, &req);
    answer(store.with_password(&name, add).await).into_response()
}

async fn auth_user_delete(
    State(store): State<Arc<KvStore>>,
    caller: Caller,
    Json(req): Json<AuthUserDeleteRequest>,
) -> Answer<AuthUserDeleteResponse> {
    answer(store.user_delete_as(&caller, &req))
}

async fn auth_user_get(
    State(store): State<Arc<KvStore>>,
    caller: Caller,
    Json(req): Json<AuthUserGetRequest>,
) -> Answer<AuthUserGetResponse> {
    answer(store.user_get_as(&caller, &req))
}

async fn auth_user_list(
    State(store): State<Arc<KvStore>>,
    caller: Caller,
) -> Answer<AuthUserListResponse> {
    answer(store.user_list_as(&caller))
}

async fn auth_user_changepw(
    State(store): State<Arc<KvStore>>,
    caller: Caller,
    Json(body): Json<PasswordBody>,
) -> Response {
    let (name, password) = match body.password() {
        Ok(given) => given,
        Err(refusal) => return refusal,
    };
    let req = AuthUserChangePasswordRequest {
        name: name.clone(),
        password,
    };
    let change = move |store: &KvStore| store.user_change_password_as(&caller, &req);
    answer(store.with_password(&name, change).await).into_response()
}

async fn auth_user_grant_role(
    State(store): State<Arc<KvStore>>,
    caller: Caller,
    Json(req): Json<AuthUserGrantRoleRequest>,
) -> Answer<AuthUserGrantRoleResponse> {
    answer(store.user_grant_role_as(&caller, &req))
}

async fn auth_user_revoke_role(
    State(store): State<Arc<KvStore>>,
    caller: Caller,
    Json(req): Json<AuthUserRevokeRoleRequest>,
) -> Answer<AuthUserRevokeRoleResponse> {
    answer(store.user_revoke_role_as(&caller, &req))
}

async fn auth_role_add(
    State(store): State<Arc<KvStore>>,
    caller: Caller,
    Json(req): Json<AuthRoleAddRequest>,
) -> Answer<AuthRoleAddResponse> {
    answer(store.role_add_as(&caller, &req))
}

async fn auth_role_delete(
    State(store): State<Arc<KvStore>>,
    caller: Caller,
    Json(req): Json<AuthRoleDeleteRequest>,
) -> Answer<AuthRoleDeleteResponse> {
    answer(store.role_delete_as(&caller, &req))
}

async fn auth_role_get(
    State(store): State<Arc<KvStore>>,
    caller: Caller,
    Json(req): Json<AuthRoleGetRequest>,
) -> Answer<AuthRoleGetResponse> {
    let role = store.role_get_as(&caller, &req);
    answer(role.map(|mut role| {
        role.perm = role.perm.into_iter().map(encode_permission).collect();
        role
    }))
}

async fn auth_role_list(
    State(store): State<Arc<KvStore>>,
    caller: Caller,
) -> Answer<AuthRoleListResponse> {
    answer(store.role_list_as(&caller))
}

async fn auth_role_grant_permission(
    State(store): State<Arc<KvStore>>,
    caller: Caller,
    Json(mut req): Json<AuthRoleGrantPermissionRequest>,
) -> Answer<AuthRoleGrantPermissionResponse> {
    let perm = &mut req.perm;
    (perm.key, perm.range_end) = read_permission(&perm.key, &perm.range_end)?;
    answer(store.role_grant_permission_as(&caller, &req))
}

async fn auth_role_revoke_permission(
    State(store): State<Arc<KvStore>>,
    caller: Caller,
    Json(mut req): Json<AuthRoleRevokePermissionRequest>,
) -> Answer<AuthRoleRevokePermissionResponse> {
    (req.key, req.range_end) = read_permission(&req.key, &req.range_end)?;
    answer(store.role_revoke_permission_as(&caller, &req))
}

// ── Maintenance ────────────────────────────────────────────────────────────

async fn maintenance_status(
    State(store): State<Arc<KvStore>>,
    caller: Caller,
) -> Answer<serde_json::Value> {
    let look = |store: &KvStore| Ok(store.status());
    answer(store.read_as(&caller, |judge| judge.root(), look))
}

async fn maintenance_alarm(
    State(store): State<Arc<KvStore>>,
    caller: Caller,
    Json(req): Json<AlarmRequest>,
) -> Answer<AlarmResponse> {
    let alarm = |store: &KvStore| Ok(store.alarm(&req));
    answer(store.read_as(&caller, |judge| judge.alarm(&req), alarm))
}

async fn maintenance_defragment(
    State(store): State<Arc<KvStore>>,
    caller: Caller,
) -> Answer<DefragmentResponse> {
    let look = |store: &KvStore| Ok(store.defragment());
    answer(store.read_as(&caller, |judge| judge.root(), look))
}

async fn maintenance_hash(
    State(store): State<Arc<KvStore>>,
    caller: Caller,
) -> Answer<HashResponse> {
    let look = |store: &KvStore| Ok(store.hash());
    answer(store.read_as(&caller, |judge| judge.root(), look))
}

async fn maintenance_snapshot(
    State(store): State<Arc<KvStore>>,
    caller: Caller,
) -> Answer<SnapshotResponse> {
    let look = |store: &KvStore| Ok(store.snapshot());
    answer(store.read_as(&caller, |judge| judge.root(), look))
}

// ── Cluster ────────────────────────────────────────────────────────────────

async fn cluster_member_add(
    State(store): State<Arc<KvStore>>,
    caller: Caller,
    Json(req): Json<MemberAddRequest>,
) -> Answer<MemberAddResponse> {
    let change = |writer: &Writer| Ok(writer.store().member_add(&req));
    answer(store.write_as(&caller, |judge| judge.root(), change))
}

async fn cluster_member_remove(
    State(store): State<Arc<KvStore>>,
    caller: Caller,
    Json(req): Json<MemberRemoveRequest>,
) -> Answer<MemberRemoveResponse> {
    let change = |writer: &Writer| writer.store().member_remove(&req);
    answer(store.write_as(&caller, |judge| judge.root(), change))
}

async fn cluster_member_update(
    State(store): State<Arc<KvStore>>,
    caller: Caller,
    Json(req): Json<MemberUpdateRequest>,
) -> Answer<MemberUpdateResponse> {
    let change = |writer: &Writer| writer.store().member_update(&req);
    answer(store.write_as(&caller, |judge| judge.root(), change))
}

async fn cluster_member_list(
    State(store): State<Arc<KvStore>>,
    caller: Caller,
) -> Answer<MemberListResponse> {
    let look = |store: &KvStore| Ok(store.member_list());
    answer(store.read_as(&caller, |judge| judge.signed_in(), look))
}

// ── Cluster v3.6: promotion + joint consensus ─────────────────────────────

async fn cluster_member_promote(
    State(store): State<Arc<KvStore>>,
    caller: Caller,
    Json(req): Json<MemberPromoteRequest>,
) -> Answer<MemberPromoteResponse> {
    let change = |writer: &Writer| writer.store().member_promote(&req);
    answer(store.write_as(&caller, |judge| judge.root(), change))
}

async fn cluster_joint_enter(
    State(store): State<Arc<KvStore>>,
    caller: Caller,
    Json(req): Json<EnterJointRequest>,
) -> Answer<EnterJointResponse> {
    let change = |writer: &Writer| writer.store().enter_joint(&req);
    answer(store.write_as(&caller, |judge| judge.root(), change))
}

async fn cluster_joint_leave(
    State(store): State<Arc<KvStore>>,
    caller: Caller,
) -> Answer<LeaveJointResponse> {
    let change = |writer: &Writer| writer.store().leave_joint();
    answer(store.write_as(&caller, |judge| judge.root(), change))
}

// ── Maintenance v3.6: streamed snapshot ───────────────────────────────────

async fn maintenance_snapshot_stream(
    State(store): State<Arc<KvStore>>,
    caller: Caller,
) -> Answer<Vec<SnapshotChunk>> {
    let look = |store: &KvStore| Ok(store.snapshot_stream());
    answer(store.read_as(&caller, |judge| judge.root(), look))
}

// ── Version ────────────────────────────────────────────────────────────────

async fn version(State(store): State<Arc<KvStore>>) -> Json<VersionResponse> {
    Json(store.version())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request};
    use tower::util::ServiceExt;

    fn test_app() -> Router {
        create_router(Arc::new(KvStore::new()))
    }

    async fn post_json(
        app: Router,
        path: &str,
        body: serde_json::Value,
    ) -> axum::response::Response {
        app.oneshot(
            Request::builder()
                .method("POST")
                .uri(path)
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_vec(&body).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap()
    }

    async fn get_req(app: Router, path: &str) -> axum::response::Response {
        app.oneshot(
            Request::builder()
                .method("GET")
                .uri(path)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn test_health_endpoint() {
        let resp = get_req(test_app(), "/api/etcd/health").await;
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_kv_put_range() {
        let app = test_app();
        let resp = post_json(
            app.clone(),
            "/api/etcd/v3/kv/put",
            serde_json::json!({"key": "hello", "value": "world", "prev_kv": false}),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);

        let resp2 = post_json(
            app,
            "/api/etcd/v3/kv/range",
            serde_json::json!({"key": "hello", "keys_only": false, "count_only": false}),
        )
        .await;
        assert_eq!(resp2.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_kv_compaction_endpoint() {
        let app = test_app();
        post_json(
            app.clone(),
            "/api/etcd/v3/kv/put",
            serde_json::json!({"key": "a", "value": "1", "prev_kv": false}),
        )
        .await;
        let resp = post_json(
            app,
            "/api/etcd/v3/kv/compaction",
            serde_json::json!({"revision": 1, "physical": false}),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_watch_create_endpoint() {
        let resp = post_json(
            test_app(),
            "/api/etcd/v3/watch",
            serde_json::json!({"key": "/foo", "progress_notify": false, "prev_kv": false}),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_lease_keepalive_endpoint() {
        let app = test_app();
        let grant_resp = post_json(
            app.clone(),
            "/api/etcd/v3/lease/grant",
            serde_json::json!({"TTL": 30}),
        )
        .await;
        let body = axum::body::to_bytes(grant_resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let grant: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let id = grant["ID"].as_i64().unwrap();

        let resp = post_json(
            app,
            "/api/etcd/v3/lease/keepalive",
            serde_json::json!({ "ID": id }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_lease_timetolive_endpoint() {
        let app = test_app();
        let grant_resp = post_json(
            app.clone(),
            "/api/etcd/v3/lease/grant",
            serde_json::json!({"TTL": 60}),
        )
        .await;
        let body = axum::body::to_bytes(grant_resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let grant: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let id = grant["ID"].as_i64().unwrap();

        let resp = post_json(
            app,
            "/api/etcd/v3/lease/timetolive",
            serde_json::json!({"ID": id, "keys": false}),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_lease_leases_endpoint() {
        let resp = get_req(test_app(), "/api/etcd/v3/lease/leases").await;
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_auth_enable_disable_endpoints() {
        let store = Arc::new(KvStore::new());
        crate::rbac_deeper::auto_create_root_user_role(&store, "root").unwrap();
        let app = create_router(store.clone());
        let resp = post_json(
            app.clone(),
            "/api/etcd/v3/auth/enable",
            serde_json::json!({}),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        // It is root that disables it (`needAdminPermission` in etcd's
        // `server/etcdserver/apply/apply_auth.go`).
        let resp2 = post_json(app, "/api/etcd/v3/auth/disable", serde_json::json!({})).await;
        assert_eq!(resp2.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn test_auth_authenticate_endpoint() {
        let resp = post_json(
            test_app(),
            "/api/etcd/v3/auth/authenticate",
            serde_json::json!({"name": "user", "password": "pass"}),
        )
        .await;
        // `ErrGRPCAuthNotEnabled`: there is nothing to sign in to.
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn test_auth_user_add_delete_endpoints() {
        let app = test_app();
        let add = post_json(
            app.clone(),
            "/api/etcd/v3/auth/user/add",
            serde_json::json!({"name": "testuser", "password": "pw"}),
        )
        .await;
        assert_eq!(add.status(), StatusCode::OK);

        let del = post_json(
            app,
            "/api/etcd/v3/auth/user/delete",
            serde_json::json!({"name": "testuser"}),
        )
        .await;
        assert_eq!(del.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_auth_user_get_endpoint() {
        let app = test_app();
        post_json(
            app.clone(),
            "/api/etcd/v3/auth/user/add",
            serde_json::json!({"name": "u", "password": "p"}),
        )
        .await;
        let resp = post_json(
            app,
            "/api/etcd/v3/auth/user/get",
            serde_json::json!({"name": "u"}),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_auth_user_list_endpoint() {
        let resp = post_json(
            test_app(),
            "/api/etcd/v3/auth/user/list",
            serde_json::json!({}),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_auth_user_changepw_endpoint() {
        let app = test_app();
        post_json(
            app.clone(),
            "/api/etcd/v3/auth/user/add",
            serde_json::json!({"name": "pw_user", "password": "old"}),
        )
        .await;
        let resp = post_json(
            app,
            "/api/etcd/v3/auth/user/changepw",
            serde_json::json!({"name": "pw_user", "password": "new"}),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_auth_role_add_get_delete_endpoints() {
        let app = test_app();
        let add = post_json(
            app.clone(),
            "/api/etcd/v3/auth/role/add",
            serde_json::json!({"name": "testrole"}),
        )
        .await;
        assert_eq!(add.status(), StatusCode::OK);

        let get = post_json(
            app.clone(),
            "/api/etcd/v3/auth/role/get",
            serde_json::json!({"role": "testrole"}),
        )
        .await;
        assert_eq!(get.status(), StatusCode::OK);

        let del = post_json(
            app,
            "/api/etcd/v3/auth/role/delete",
            serde_json::json!({"role": "testrole"}),
        )
        .await;
        assert_eq!(del.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_auth_role_list_endpoint() {
        let resp = post_json(
            test_app(),
            "/api/etcd/v3/auth/role/list",
            serde_json::json!({}),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_auth_user_grant_revoke_role_endpoints() {
        let app = test_app();
        post_json(
            app.clone(),
            "/api/etcd/v3/auth/user/add",
            serde_json::json!({"name": "u", "password": "p"}),
        )
        .await;
        post_json(
            app.clone(),
            "/api/etcd/v3/auth/role/add",
            serde_json::json!({"name": "r"}),
        )
        .await;

        let grant = post_json(
            app.clone(),
            "/api/etcd/v3/auth/user/grant",
            serde_json::json!({"user": "u", "role": "r"}),
        )
        .await;
        assert_eq!(grant.status(), StatusCode::OK);

        let revoke = post_json(
            app,
            "/api/etcd/v3/auth/user/revoke",
            serde_json::json!({"name": "u", "role": "r"}),
        )
        .await;
        assert_eq!(revoke.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_auth_role_grant_permission_endpoint() {
        let app = test_app();
        post_json(
            app.clone(),
            "/api/etcd/v3/auth/role/add",
            serde_json::json!({"name": "myrole"}),
        )
        .await;

        let resp = post_json(
            app,
            "/api/etcd/v3/auth/role/grant",
            serde_json::json!({
                "name": "myrole",
                "perm": {"perm_type": "Write", "key": "L2RhdGEv", "range_end": "L2RhdGEw"}
            }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_maintenance_alarm_endpoint() {
        let resp = post_json(
            test_app(),
            "/api/etcd/v3/maintenance/alarm",
            serde_json::json!({"action": "Get", "member_id": 0, "alarm": "None"}),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_maintenance_defragment_endpoint() {
        let resp = post_json(
            test_app(),
            "/api/etcd/v3/maintenance/defragment",
            serde_json::json!({}),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_maintenance_hash_endpoint() {
        let resp = post_json(
            test_app(),
            "/api/etcd/v3/maintenance/hash",
            serde_json::json!({}),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_maintenance_snapshot_endpoint() {
        let resp = post_json(
            test_app(),
            "/api/etcd/v3/maintenance/snapshot",
            serde_json::json!({}),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_cluster_member_list_endpoint() {
        let resp = post_json(
            test_app(),
            "/api/etcd/v3/cluster/member/list",
            serde_json::json!({}),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_cluster_member_add_endpoint() {
        let resp = post_json(
            test_app(),
            "/api/etcd/v3/cluster/member/add",
            serde_json::json!({"peer_ur_ls": ["http://peer:2380"], "is_learner": false}),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_cluster_member_remove_endpoint() {
        let app = test_app();
        let add_resp = post_json(
            app.clone(),
            "/api/etcd/v3/cluster/member/add",
            serde_json::json!({"peer_ur_ls": ["http://peer2:2380"], "is_learner": false}),
        )
        .await;
        let body = axum::body::to_bytes(add_resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let added: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let new_id = added["member"]["id"].as_u64().unwrap();

        let resp = post_json(
            app,
            "/api/etcd/v3/cluster/member/remove",
            serde_json::json!({"ID": new_id}),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_cluster_member_update_endpoint() {
        let resp = post_json(
            test_app(),
            "/api/etcd/v3/cluster/member/update",
            serde_json::json!({"ID": 1, "peer_ur_ls": ["http://newpeer:2380"]}),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_version_endpoint() {
        let resp = get_req(test_app(), "/api/etcd/v3/version").await;
        assert_eq!(resp.status(), StatusCode::OK);
    }

    // ── v3.6 routes — feat/cave-etcd-raft-lease-001 ─────────────────────

    #[tokio::test]
    async fn test_cluster_member_promote_route_404_for_unknown() {
        // cite: etcd v3.6 server/etcdserver/api/v3rpc/cluster.go MemberPromote
        // tenant_id: route-001 (route-level smoke test, no kv data)
        let resp = post_json(
            test_app(),
            "/api/etcd/v3/cluster/member/promote",
            serde_json::json!({"ID": 9_999}),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn test_cluster_member_promote_route_promotes_learner() {
        // cite: etcd v3.6 server/etcdserver/api/v3rpc/cluster.go MemberPromote(OK)
        // tenant_id: route-002
        let app = test_app();
        let add = post_json(
            app.clone(),
            "/api/etcd/v3/cluster/member/add",
            serde_json::json!({"peer_ur_ls": ["http://learner:2380"], "is_learner": true}),
        )
        .await;
        let body = axum::body::to_bytes(add.into_body(), usize::MAX)
            .await
            .unwrap();
        let added: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let id = added["member"]["id"].as_u64().unwrap();
        let resp = post_json(
            app,
            "/api/etcd/v3/cluster/member/promote",
            serde_json::json!({"ID": id}),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_cluster_joint_enter_and_leave_routes() {
        // cite: etcd v3.6 raft/confchange/confchange.go EnterJoint+LeaveJoint
        // tenant_id: route-003
        let app = test_app();
        let enter = post_json(
            app.clone(),
            "/api/etcd/v3/cluster/joint/enter",
            serde_json::json!({
                "adds": [{"peer_ur_ls": ["http://new:2380"], "is_learner": false}],
                "removes": []
            }),
        )
        .await;
        assert_eq!(enter.status(), StatusCode::OK);

        let leave = post_json(
            app,
            "/api/etcd/v3/cluster/joint/leave",
            serde_json::json!({}),
        )
        .await;
        assert_eq!(leave.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_cluster_joint_leave_without_enter_400() {
        // cite: etcd v3.6 raft/confchange/confchange.go ErrNoJoint
        // tenant_id: route-004
        let resp = post_json(
            test_app(),
            "/api/etcd/v3/cluster/joint/leave",
            serde_json::json!({}),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn test_maintenance_snapshot_stream_route() {
        // cite: etcd v3.6 server/etcdserver/api/v3rpc/maintenance.go Snapshot
        // tenant_id: route-005
        let app = test_app();
        post_json(
            app.clone(),
            "/api/etcd/v3/kv/put",
            serde_json::json!({"key": "Zm9v", "value": "YmFy", "prev_kv": false}),
        )
        .await;
        let resp = post_json(
            app,
            "/api/etcd/v3/maintenance/snapshot/stream",
            serde_json::json!({}),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let chunks: Vec<serde_json::Value> = serde_json::from_slice(&body).unwrap();
        assert!(!chunks.is_empty());
        assert_eq!(chunks[0]["checksum"].as_str().unwrap().len(), 64);
    }

    // ── Raft bridge dispatch (write-path redirection) ─────────────────────

    use crate::raft_bridge::test_doubles::RecordingBridge;
    use std::sync::atomic::Ordering as AtomicOrd;

    fn app_with_bridge(bridge: Arc<RecordingBridge>) -> (Router, Arc<RecordingBridge>) {
        let kv = Arc::new(KvStore::new());
        let dyn_bridge: SharedRaftBridge = bridge.clone();
        let app = create_router_with_bridge(kv, Some(dyn_bridge));
        (app, bridge)
    }

    #[tokio::test]
    async fn kv_put_leader_proposes_and_returns_200() {
        let bridge = Arc::new(RecordingBridge::leader());
        let (app, b) = app_with_bridge(bridge);
        let resp = post_json(
            app,
            "/api/etcd/v3/kv/put",
            serde_json::json!({
                "key": b64::encode(b"/foo"),
                "value": b64::encode(b"bar"),
                "lease": null,
                "prev_kv": false,
            }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        // The bridge recorded the propose call with decoded args.
        let calls = b.put_calls.lock().unwrap();
        assert_eq!(calls.len(), 1, "bridge should see one propose_put call");
        assert_eq!(calls[0].0, "/foo");
        assert_eq!(calls[0].1, "bar");
    }

    #[tokio::test]
    async fn kv_put_follower_returns_503_with_leader_location_header() {
        let bridge = Arc::new(RecordingBridge::follower(Some(
            "https://10.0.0.1:6443".to_string(),
        )));
        let (app, b) = app_with_bridge(bridge);
        let resp = post_json(
            app,
            "/api/etcd/v3/kv/put",
            serde_json::json!({
                "key": b64::encode(b"/foo"),
                "value": b64::encode(b"bar"),
                "lease": null,
                "prev_kv": false,
            }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        let loc = resp.headers().get(axum::http::header::LOCATION);
        assert!(loc.is_some(), "Location header must be set on 503");
        assert_eq!(loc.unwrap().to_str().unwrap(), "https://10.0.0.1:6443");
        // The follower still recorded the propose attempt (it's the
        // bridge's job to reject it, not the route handler).
        assert_eq!(b.propose_count.load(AtomicOrd::Relaxed), 1);
    }

    #[tokio::test]
    async fn kv_put_follower_without_known_leader_returns_503_no_location() {
        let bridge = Arc::new(RecordingBridge::follower(None));
        let (app, _) = app_with_bridge(bridge);
        let resp = post_json(
            app,
            "/api/etcd/v3/kv/put",
            serde_json::json!({
                "key": b64::encode(b"/foo"),
                "value": b64::encode(b"bar"),
                "lease": null,
                "prev_kv": false,
            }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(resp.headers().get(axum::http::header::LOCATION).is_none());
    }

    #[tokio::test]
    async fn kv_put_bridge_timeout_returns_504() {
        let bridge = Arc::new(RecordingBridge::leader());
        bridge.force_timeout.store(true, AtomicOrd::Relaxed);
        let (app, _) = app_with_bridge(bridge);
        let resp = post_json(
            app,
            "/api/etcd/v3/kv/put",
            serde_json::json!({
                "key": b64::encode(b"/foo"),
                "value": b64::encode(b"bar"),
                "lease": null,
                "prev_kv": false,
            }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::GATEWAY_TIMEOUT);
    }

    #[tokio::test]
    async fn kv_delete_range_leader_proposes_and_returns_200() {
        let bridge = Arc::new(RecordingBridge::leader());
        let (app, b) = app_with_bridge(bridge);
        let resp = post_json(
            app,
            "/api/etcd/v3/kv/deleterange",
            serde_json::json!({
                "key": b64::encode(b"/foo"),
                "range_end": null,
                "prev_kv": false,
            }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let calls = b.delete_calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "/foo");
        assert_eq!(calls[0].1, None);
    }

    #[tokio::test]
    async fn kv_delete_range_follower_returns_503_with_location() {
        let bridge = Arc::new(RecordingBridge::follower(Some(
            "https://10.0.0.2:6443".to_string(),
        )));
        let (app, _) = app_with_bridge(bridge);
        let resp = post_json(
            app,
            "/api/etcd/v3/kv/deleterange",
            serde_json::json!({
                "key": b64::encode(b"/foo"),
                "range_end": null,
                "prev_kv": false,
            }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            resp.headers()
                .get(axum::http::header::LOCATION)
                .unwrap()
                .to_str()
                .unwrap(),
            "https://10.0.0.2:6443"
        );
    }

    #[tokio::test]
    async fn kv_delete_range_with_range_end_propagates_to_bridge() {
        let bridge = Arc::new(RecordingBridge::leader());
        let (app, b) = app_with_bridge(bridge);
        let resp = post_json(
            app,
            "/api/etcd/v3/kv/deleterange",
            serde_json::json!({
                "key": b64::encode(b"/a"),
                "range_end": b64::encode(b"/z"),
                "prev_kv": false,
            }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let calls = b.delete_calls.lock().unwrap();
        assert_eq!(calls[0].1.as_deref(), Some("/z"));
    }

    #[tokio::test]
    async fn kv_put_without_bridge_uses_direct_path() {
        // No bridge installed → behaviour is identical to the original
        // single-node mode. Confirm the row landed and the response
        // header carries a revision.
        let app = test_app();
        let resp = post_json(
            app.clone(),
            "/api/etcd/v3/kv/put",
            serde_json::json!({
                "key": b64::encode(b"/direct"),
                "value": b64::encode(b"path"),
                "lease": null,
                "prev_kv": false,
            }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(v["header"]["revision"].as_u64().unwrap() >= 1);
        // Read it back.
        let resp = post_json(
            app,
            "/api/etcd/v3/kv/range",
            serde_json::json!({
                "key": b64::encode(b"/direct"),
                "range_end": null,
                "limit": null,
                "revision": null,
                "keys_only": false,
                "count_only": false,
            }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
    }
}
