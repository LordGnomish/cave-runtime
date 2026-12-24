// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What stands in front of the routes on the two ports of a cluster.
//!
//! On 6443 [`Access`] decides about every request. etcd holds everything, so
//! on 2379 there is one question for all of its routes: whether it is somebody
//! who may have everything, or the control plane itself.

use crate::cluster_defaults::{ADMINISTRATOR, group_of};
use crate::cluster_tls::Caller;
use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::extract::{FromRequestParts, Request, State};
use axum::http::header::CONTENT_TYPE;
use axum::http::request::Parts;
use axum::http::{Method, StatusCode};
use axum::middleware::{Next, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use cave_apiserver::access::{Access, Decision, Identity, MASTERS, Refusal};
use cave_apiserver::api::body::content_type;
use std::sync::Arc;

/// The size of the body that nobody can send. A request for a certificate, with
/// a token and a name, has about one kilobyte.
const NOBODYS_BODY: usize = 16 * 1024;

/// The size of an object that has to be looked at before it is stored: as much
/// as the routes take themselves (`axum::extract::DefaultBodyLimit`).
const OBJECT: usize = 2 * 1024 * 1024;

/// The routes on 6443, behind [`Access`].
pub fn apiserver(routes: Router, access: Access) -> Router {
    routes.layer(from_fn_with_state(access, before_the_apiserver))
}

/// The routes on 2379, for those who may have everything in `cluster`.
pub fn etcd(routes: Router, cluster: &str) -> Router {
    let group: Arc<str> = group_of(cluster).into();
    routes.layer(from_fn_with_state(group, before_etcd))
}

async fn before_the_apiserver(
    State(access): State<Access>,
    request: Request,
    next: Next,
) -> Response {
    let caller = Caller::of(&request);
    let who = caller.identity();
    let decision = access.decide(who, request.method(), request.uri());
    let mut request = request;
    let request = match decision {
        Decision::Refused(refusal) => {
            log(who, &request, &refusal);
            return refusal.into_response();
        }
        Decision::Allowed if who.is_some() => request,
        Decision::AllowedTo(node) => {
            request.extensions_mut().insert(node);
            request
        }
        Decision::Allowed => {
            let most = match *request.method() {
                Method::POST => NOBODYS_BODY,
                _ => 0,
            };
            match whole(request, most).await {
                Ok((request, _)) => request,
                Err(answer) => return answer,
            }
        }
        Decision::AllowedFor(check) => {
            let (request, body) = match whole(request, OBJECT).await {
                Ok(read) => read,
                Err(answer) => return answer,
            };
            if let Err(refusal) = check.examine(content_type(request.headers()), &body) {
                log(who, &request, &refusal);
                return refusal.into_response();
            }
            request
        }
    };
    let mut request = request;
    if let Some(who) = who {
        let no_create = access.no_create(who, request.method(), request.uri());
        if let Some(answer) = no_create {
            request.extensions_mut().insert(answer);
        }
    }
    next.run(request).await
}

async fn before_etcd(State(group): State<Arc<str>>, request: Request, next: Next) -> Response {
    let caller = Caller::of(&request);
    let who = caller.identity();
    let refusal = match who {
        None => Refusal::unauthorized(),
        Some(who) if may_use_etcd(who, &group) => return next.run(request).await,
        Some(who) => Refusal::forbidden(who, "use etcd"),
    };
    log(who, &request, &refusal);
    if is_grpc(&request) {
        return refused_to_grpc(&refusal);
    }
    refusal.into_response()
}

/// Whether a client of etcd sends this, which looks for the status in another
/// place than that of HTTP.
pub fn is_grpc(request: &Request) -> bool {
    let kind = request.headers().get(CONTENT_TYPE);
    kind.is_some_and(|kind| kind.as_bytes().starts_with(b"application/grpc"))
}

fn refused_to_grpc(refusal: &Refusal) -> Response {
    match refusal.code() {
        StatusCode::UNAUTHORIZED => grpc_error(16, "the certificate is nobody's"),
        _ => grpc_error(7, "etcdserver: permission denied"),
    }
}

/// An error for a client of etcd. An answer without a body has the status of
/// gRPC among its headers, and the message in ASCII ("Responses" in gRPC's
/// PROTOCOL-HTTP2.md).
pub fn grpc_error(status: u8, message: &str) -> Response {
    let encoded = message.bytes().map(|byte| match byte {
        b' '..=b'~' if byte != b'%' => char::from(byte).to_string(),
        _ => format!("%{byte:02X}"),
    });
    let headers = [
        ("content-type", "application/grpc".to_owned()),
        ("grpc-status", status.to_string()),
        ("grpc-message", encoded.collect()),
    ];
    headers.into_response()
}

/// The masters, the administrator that `cluster init` has made, and the nodes
/// of the control plane. No role gives it: what is in etcd is behind the
/// apiserver, which would not be asked.
fn may_use_etcd(who: &Identity, group_of_the_cluster: &str) -> bool {
    who.is_in(MASTERS)
        || who.peer_number().is_some()
        || who.user == ADMINISTRATOR && who.is_in(group_of_the_cluster)
}

fn log(who: Option<&Identity>, request: &Request, refusal: &Refusal) {
    tracing::debug!(
        user = who.map(|who| who.user.as_str()),
        method = %request.method(),
        path = request.uri().path(),
        code = refusal.code().as_u16(),
        "refused"
    );
}

/// Reads the body of a request that is no larger than `most`. Returns the
/// request as it was, and the body.
async fn whole(request: Request, most: usize) -> Result<(Request, Bytes), Response> {
    let (parts, body) = request.into_parts();
    match to_bytes(body, most).await {
        Ok(body) => Ok((Request::from_parts(parts, Body::from(body.clone())), body)),
        // It is larger, or it has not come to its end.
        Err(_) => {
            let message = format!("the body of this request can have {most} bytes\n");
            Err((StatusCode::PAYLOAD_TOO_LARGE, message).into_response())
        }
    }
}

// ── The nodes of the control plane ───────────────────────────────────────────

/// The node of the control plane that sends a request, by its certificate. A
/// route that takes one answers nobody else.
pub struct Peer(Identity, u64);

impl Peer {
    /// Whether a message that says it is from node `number` is from this one.
    pub fn speaks_for(&self, number: u64) -> Result<(), Refusal> {
        let Self(who, own) = self;
        match *own == number {
            true => Ok(()),
            false => Err(Refusal::forbidden(
                who,
                format_args!("speak for node {number}"),
            )),
        }
    }

    #[cfg(test)]
    pub fn number(number: u64) -> Self {
        let user = cave_apiserver::access::peer_user(number);
        let groups = vec![cave_apiserver::access::PEERS.into()];
        Self(Identity { user, groups }, number)
    }
}

impl<S: Sync> FromRequestParts<S> for Peer {
    type Rejection = Refusal;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Refusal> {
        let caller = parts.extensions.get::<Caller>();
        let who = caller
            .and_then(Caller::identity)
            .ok_or_else(Refusal::unauthorized)?;
        match who.peer_number() {
            Some(number) => Ok(Self(who.clone(), number)),
            None => Err(Refusal::forbidden(
                who,
                "speak for a node of the control plane",
            )),
        }
    }
}
