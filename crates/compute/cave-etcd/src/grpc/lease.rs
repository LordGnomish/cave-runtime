// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! `Lease`: `server/etcdserver/api/v3rpc/lease.go`.

use super::{caller, Answer, Server};
use crate::auth::Caller;
use crate::error::EtcdError;
use crate::models::{LeaseGrantRequest, LeaseKeepAliveRequest, LeaseTTLRequest};
use crate::pb::{self, lease_server::Lease};
use std::pin::Pin;
use tokio_stream::{Stream, StreamExt};
use tonic::{Request, Response, Status, Streaming};

#[tonic::async_trait]
impl Lease for Server {
    async fn lease_grant(
        &self,
        req: Request<pb::LeaseGrantRequest>,
    ) -> Answer<pb::LeaseGrantResponse> {
        let caller = caller(req.metadata());
        let req = req.into_inner();
        self.of_one_node("leases do")?;
        let grant = LeaseGrantRequest {
            ttl: req.ttl,
            id: Some(req.id),
        };
        let lease = self
            .store
            .write_as(&caller, |j| j.signed_in(), |w| w.lease_grant(&grant))?;
        Ok(Response::new(pb::LeaseGrantResponse {
            header: self.header(None),
            id: lease.id,
            ttl: lease.ttl,
            error: String::new(),
        }))
    }

    async fn lease_revoke(
        &self,
        req: Request<pb::LeaseRevokeRequest>,
    ) -> Answer<pb::LeaseRevokeResponse> {
        let caller = caller(req.metadata());
        let id = req.into_inner().id;
        self.of_one_node("leases do")?;
        self.store
            .write_as(&caller, |j| j.write_lease(id), |w| w.lease_revoke(id))?;
        let header = self.header(None);
        Ok(Response::new(pb::LeaseRevokeResponse { header }))
    }

    type LeaseKeepAliveStream =
        Pin<Box<dyn Stream<Item = Result<pb::LeaseKeepAliveResponse, Status>> + Send>>;

    async fn lease_keep_alive(
        &self,
        req: Request<Streaming<pb::LeaseKeepAliveRequest>>,
    ) -> Answer<Self::LeaseKeepAliveStream> {
        let caller = caller(req.metadata());
        let server = self.clone();
        // It ends where the client's side does.
        let requests = req.into_inner().map_while(Result::ok);
        let answers = requests.map(move |req| server.renew(&caller, req.id));
        Ok(Response::new(Box::pin(answers)))
    }

    async fn lease_time_to_live(
        &self,
        req: Request<pb::LeaseTimeToLiveRequest>,
    ) -> Answer<pb::LeaseTimeToLiveResponse> {
        let caller = caller(req.metadata());
        let pb::LeaseTimeToLiveRequest { id, keys } = req.into_inner();
        let ask = LeaseTTLRequest { id, keys };
        let decide = |judge: &crate::auth::Judge| judge.read_lease(id, keys);
        let found = self
            .store
            .write_as(&caller, decide, |w| w.store().lease_timetolive(&ask));
        let mut resp = pb::LeaseTimeToLiveResponse {
            header: self.header(None),
            id,
            // One that there is not has no error.
            ttl: -1,
            ..Default::default()
        };
        match found {
            Ok(lease) => {
                resp.ttl = lease.ttl;
                resp.granted_ttl = lease.granted_ttl;
                resp.keys = lease.keys;
            }
            Err(EtcdError::LeaseNotFound(_)) => {}
            Err(e) => return Err(e.into()),
        }
        Ok(Response::new(resp))
    }

    async fn lease_leases(
        &self,
        req: Request<pb::LeaseLeasesRequest>,
    ) -> Answer<pb::LeaseLeasesResponse> {
        let caller = caller(req.metadata());
        let all = self.store.write_as(
            &caller,
            |j| j.all_leases(),
            |w| Ok(w.store().lease_leases()),
        )?;
        let mut leases: Vec<_> = all
            .leases
            .iter()
            .map(|l| pb::LeaseStatus { id: l.id })
            .collect();
        leases.sort_by_key(|lease| lease.id);
        Ok(Response::new(pb::LeaseLeasesResponse {
            header: self.header(None),
            leases,
        }))
    }
}

impl Server {
    /// `leaseKeepAlive`: a lease that there is not has 0 seconds, which is how
    /// a client learns of it.
    fn renew(&self, caller: &Caller, id: i64) -> Result<pb::LeaseKeepAliveResponse, Status> {
        let renew = |writer: &crate::store::Writer| {
            writer
                .store()
                .lease_keepalive(&LeaseKeepAliveRequest { id })
        };
        let renewed = self.store.write_as(caller, |j| j.write_lease(id), renew);
        let ttl = match renewed {
            Ok(lease) => lease.ttl,
            Err(EtcdError::LeaseNotFound(_)) => 0,
            Err(e) => return Err(e.into()),
        };
        Ok(pb::LeaseKeepAliveResponse {
            header: self.header(None),
            id,
            ttl,
        })
    }
}
