// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The gRPC services of etcd, for etcd's own clients.
//!
//! The handlers are those of `server/etcdserver/api/v3rpc` (Apache-2.0): what a
//! request has to be like, who may ask, and what the answer says. Who may ask is
//! decided by the [`Judge`](crate::auth::Judge) that decides for the HTTP
//! routes too. [`Server::routes`] are routes like any others, so they can be on
//! one port with those.
//!
//! With a Raft bridge a write has to be the same on every node, and the bridge
//! takes a plain put or delete of text. What it cannot carry is refused with
//! `Unimplemented` and changes nothing.

mod auth;
mod kv;
mod lease;
mod maintenance;
mod watch;

use crate::auth::Caller;
use crate::error::EtcdError;
use crate::metrics;
use crate::pb;
use crate::raft_bridge::{RaftBridgeError, SharedRaftBridge};
use crate::store::KvStore;
use axum::extract::Request;
use axum::http::{header::CONTENT_TYPE, StatusCode, Version};
use axum::middleware::{from_fn, from_fn_with_state, Next};
use axum::response::IntoResponse;
use axum::routing::post_service;
use axum::Router;
use prost::Message;
use std::sync::Arc;
use std::time::Duration;
use tonic::metadata::MetadataMap;
use tonic::{Code, Response, Status};

pub(crate) use auth::permission_of_etcd;
pub(crate) use maintenance::alarms;

/// The largest request, `embed.DefaultMaxRequestBytes`.
const LARGEST_REQUEST: usize = 1536 * 1024;

/// What one message may have, `grpcOverheadBytes` more.
const LARGEST_MESSAGE: usize = LARGEST_REQUEST + 512 * 1024;

/// How often a watch that has asked for it hears that there is nothing new
/// (`progressReportInterval`).
const PROGRESS_INTERVAL: Duration = Duration::from_secs(10 * 60);

/// The services, on one store.
#[derive(Clone)]
pub struct Server {
    store: Arc<KvStore>,
    bridge: Option<SharedRaftBridge>,
    progress_interval: Duration,
}

impl Server {
    pub fn new(store: Arc<KvStore>, bridge: Option<SharedRaftBridge>) -> Self {
        Self {
            store,
            bridge,
            progress_interval: PROGRESS_INTERVAL,
        }
    }

    /// Like `--watch-progress-notify-interval`.
    pub fn progress_every(mut self, interval: Duration) -> Self {
        self.progress_interval = interval;
        self
    }

    pub fn routes(self) -> Router {
        use pb::{
            auth_server::AuthServer, cluster_server::ClusterServer, kv_server::KvServer,
            lease_server::LeaseServer, maintenance_server::MaintenanceServer,
            watch_server::WatchServer,
        };
        // One place for each: a route is the name of the service.
        macro_rules! route {
            ($router:expr, $service:ident) => {
                $router.route(
                    &format!(
                        "/{}/{{method}}",
                        <$service<Self> as tonic::server::NamedService>::NAME
                    ),
                    // Every call is a POST.
                    post_service(
                        $service::new(self.clone()).max_decoding_message_size(LARGEST_MESSAGE),
                    ),
                )
            };
        }
        let router = Router::new();
        let router = route!(router, KvServer);
        let router = route!(router, WatchServer);
        let router = route!(router, LeaseServer);
        let router = route!(router, ClusterServer);
        let router = route!(router, MaintenanceServer);
        route!(router, AuthServer)
            .route_layer(from_fn_with_state(self.store.clone(), metrics::count))
            .route_layer(from_fn(only_grpc))
    }

    /// `header.fill`: the last revision, where the answer names no other.
    fn header(&self, given: Option<pb::ResponseHeader>) -> Option<pb::ResponseHeader> {
        let own = self.store.header();
        let revision = given.map(|header| header.revision).filter(|n| *n != 0);
        Some(pb::ResponseHeader {
            cluster_id: own.cluster_id,
            member_id: own.member_id,
            revision: revision.unwrap_or(own.revision as i64),
            raft_term: own.raft_term,
        })
    }

    /// Refuses what the nodes would not have alike.
    fn of_one_node(&self, what: &'static str) -> Result<(), Status> {
        match self.bridge {
            None => Ok(()),
            Some(_) => Err(EtcdError::OfOneNode(what).into()),
        }
    }
}

/// `grpcHandlerFunc` in `server/embed/serve.go`: a call is gRPC over HTTP/2.
async fn only_grpc(request: Request, next: Next) -> axum::response::Response {
    let kind = request.headers().get(CONTENT_TYPE);
    let kind = kind.and_then(|kind| kind.as_bytes().strip_prefix(b"application/grpc"));
    // The name of an encoding can follow, or a parameter.
    let is_grpc = kind.is_some_and(|rest| matches!(rest.first(), None | Some(b'+' | b';')));
    if !is_grpc || request.version() != Version::HTTP_2 {
        return StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response();
    }
    next.run(request).await
}

type Answer<T> = Result<Response<T>, Status>;

/// `AuthInfoFromCtx`: the token is in `token`, or else in `authorization`.
fn caller(metadata: &MetadataMap) -> Caller {
    let token = metadata.get("token");
    let token = token.or_else(|| metadata.get("authorization"));
    // What is no text is no token either, but it is there.
    let token = token.map(|value| value.to_str().unwrap_or_default());
    Caller::Client(token.map(|token| token.strip_prefix("Bearer ").unwrap_or(token).to_string()))
}

fn fits(req: &impl Message) -> Result<(), EtcdError> {
    if req.encoded_len() > LARGEST_REQUEST {
        return Err(EtcdError::RequestTooLarge);
    }
    Ok(())
}

impl From<EtcdError> for Status {
    /// `togRPCError`.
    fn from(error: EtcdError) -> Self {
        if matches!(error, EtcdError::OfOneNode(_)) {
            return Self::unimplemented(error.to_string());
        }
        match error.grpc() {
            Some((code, text)) => Self::new(Code::from_i32(code as i32), text),
            None => Self::unknown(error.to_string()),
        }
    }
}

impl From<RaftBridgeError> for Status {
    fn from(error: RaftBridgeError) -> Self {
        match error {
            RaftBridgeError::NotLeader { leader_url: None } => {
                Self::unavailable("etcdserver: no leader")
            }
            RaftBridgeError::NotLeader { .. } => {
                Self::failed_precondition("etcdserver: not leader")
            }
            RaftBridgeError::Timeout => Self::unavailable("etcdserver: request timed out"),
            RaftBridgeError::Internal(message) => Self::unknown(message),
        }
    }
}
