// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! `KV`: `server/etcdserver/api/v3rpc/key.go`.

use super::{caller, fits, Answer, Server, LARGEST_REQUEST};
use crate::auth::Caller;
use crate::error::EtcdError;
use crate::kv;
use crate::pb::{self, kv_server::Kv};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tonic::{Request, Response, Status};

#[tonic::async_trait]
impl Kv for Server {
    async fn range(&self, req: Request<pb::RangeRequest>) -> Answer<pb::RangeResponse> {
        let caller = caller(req.metadata());
        let req = req.into_inner();
        kv::check_range(&req)?;
        let range = |store: &crate::store::KvStore| store.kv_range(&req);
        let mut resp = self.store.read_as(&caller, |j| j.kv_range(&req), range)?;
        resp.header = self.header(resp.header);
        Ok(Response::new(resp))
    }

    type RangeStreamStream = ReceiverStream<Result<pb::RangeStreamResponse, Status>>;

    async fn range_stream(
        &self,
        req: Request<pb::RangeRequest>,
    ) -> Answer<Self::RangeStreamStream> {
        let caller = caller(req.metadata());
        let req = req.into_inner();
        check_range_stream(&req)?;
        // The parts are read one after the other, and nobody waits meanwhile.
        // Each is for those who may read the whole at that time.
        let (server, mut parts) = (self.clone(), kv::Parts::new(req.clone()));
        let mut next = move || {
            let read = |store: &crate::store::KvStore| parts.next(&store.keys(), LARGEST_REQUEST);
            let (mut part, is_last) = server.store.read_as(&caller, |j| j.kv_range(&req), read)?;
            part.header = part.header.and_then(|header| server.header(Some(header)));
            let range_response = Some(part);
            Ok::<_, Status>((pb::RangeStreamResponse { range_response }, is_last))
        };
        let (mut part, mut is_last) = next()?;
        let (sender, stream) = mpsc::channel(1);
        tokio::spawn(async move {
            while sender.send(Ok(part)).await.is_ok() && !is_last {
                (part, is_last) = match next() {
                    Ok(next) => next,
                    Err(error) => return drop(sender.send(Err(error)).await),
                };
            }
        });
        Ok(Response::new(ReceiverStream::new(stream)))
    }

    async fn put(&self, req: Request<pb::PutRequest>) -> Answer<pb::PutResponse> {
        let caller = caller(req.metadata());
        let req = req.into_inner();
        kv::check_put(&req)?;
        fits(&req)?;
        let mut resp = if self.bridge.is_some() {
            self.propose_put(&caller, req).await?
        } else {
            self.store
                .write_as(&caller, |j| j.kv_put(&req), |w| w.kv_put(&req))?
        };
        resp.header = self.header(resp.header);
        Ok(Response::new(resp))
    }

    async fn delete_range(
        &self,
        req: Request<pb::DeleteRangeRequest>,
    ) -> Answer<pb::DeleteRangeResponse> {
        let caller = caller(req.metadata());
        let req = req.into_inner();
        kv::check_delete_range(&req)?;
        let mut resp = if self.bridge.is_some() {
            self.propose_delete(&caller, req).await?
        } else {
            let decide = |judge: &crate::auth::Judge| judge.kv_delete_range(&req);
            self.store
                .write_as(&caller, decide, |w| w.kv_delete_range(&req))?
        };
        resp.header = self.header(resp.header);
        Ok(Response::new(resp))
    }

    async fn txn(&self, req: Request<pb::TxnRequest>) -> Answer<pb::TxnResponse> {
        let caller = caller(req.metadata());
        let req = req.into_inner();
        kv::check_txn(&req)?;
        fits(&req)?;
        self.of_one_node("transactions do")?;
        let mut resp = self
            .store
            .write_as(&caller, |j| j.kv_txn(&req), |w| w.kv_txn(&req))?;
        resp.header = self.header(resp.header);
        Ok(Response::new(resp))
    }

    async fn compact(&self, req: Request<pb::CompactionRequest>) -> Answer<pb::CompactionResponse> {
        let caller = caller(req.metadata());
        let revision = req.into_inner().revision;
        let compact = |writer: &crate::store::Writer| {
            let (store, compacted) = (writer.store(), writer.store().compaction_revision());
            // `store.compact`: what is compacted cannot be compacted again.
            match u64::try_from(revision) {
                Ok(revision) if compacted == 0 || revision > compacted => {
                    store.compact_v2(revision)
                }
                requested => Err(EtcdError::RevisionCompacted {
                    requested: requested.unwrap_or(0),
                    compacted,
                }),
            }
        };
        self.store.write_as(&caller, |j| j.root(), compact)?;
        let header = self.header(None);
        Ok(Response::new(pb::CompactionResponse { header }))
    }
}

/// `checkRangeStreamRequest`.
fn check_range_stream(req: &pb::RangeRequest) -> Result<(), Status> {
    kv::check_range(req)?;
    if !kv::is_default_ordering(req) {
        let text = "RangeStream does not support custom sort orders";
        return Err(Status::unimplemented(text));
    }
    if kv::has_revision_filters(req) {
        let text = "RangeStream does not support revision filters";
        return Err(Status::unimplemented(text));
    }
    Ok(())
}

/// The bridge takes text.
fn text(bytes: Vec<u8>) -> Result<String, Status> {
    let what = "keys and values that are no text in UTF-8 do";
    String::from_utf8(bytes).map_err(|_| EtcdError::OfOneNode(what).into())
}

impl Server {
    async fn propose_put(
        &self,
        caller: &Caller,
        req: pb::PutRequest,
    ) -> Result<pb::PutResponse, Status> {
        if req.prev_kv || req.ignore_value || req.ignore_lease {
            self.of_one_node("prev_kv, ignore_value and ignore_lease do")?;
        }
        let lease = |store: &crate::store::KvStore| store.lease_is_there(req.lease);
        self.store.read_as(caller, |j| j.kv_put(&req), lease)?;
        let lease = Some(req.lease).filter(|lease| *lease != 0);
        let (key, value) = (text(req.key)?, text(req.value)?);
        if let Some(bridge) = &self.bridge {
            bridge.propose_put(key, value, lease).await?;
        }
        Ok(pb::PutResponse::default())
    }

    async fn propose_delete(
        &self,
        caller: &Caller,
        req: pb::DeleteRangeRequest,
    ) -> Result<pb::DeleteRangeResponse, Status> {
        if req.prev_kv {
            self.of_one_node("prev_kv does")?;
        }
        let count = pb::RangeRequest {
            key: req.key.clone(),
            range_end: req.range_end.clone(),
            count_only: true,
            ..Default::default()
        };
        // The bridge does not say how many there were: it is how many there are
        // when it is asked.
        let count = |store: &crate::store::KvStore| store.kv_range(&count);
        let decide = |judge: &crate::auth::Judge| judge.kv_delete_range(&req);
        let deleted = self.store.read_as(caller, decide, count)?.count;
        let end = Some(req.range_end).filter(|end| !end.is_empty());
        let (key, end) = (text(req.key)?, end.map(text).transpose()?);
        if let Some(bridge) = &self.bridge {
            bridge.propose_delete(key, end).await?;
        }
        Ok(pb::DeleteRangeResponse {
            deleted,
            ..Default::default()
        })
    }
}
