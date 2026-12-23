// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! `Maintenance` and `Cluster`: `maintenance.go` and `member.go` in
//! `server/etcdserver/api/v3rpc`.

use super::{caller, Answer, Server};
use crate::error::EtcdError;
use crate::models::{self, AlarmAction, AlarmType};
use crate::mvcc::Keys;
use crate::pb::{self, cluster_server::Cluster, maintenance_server::Maintenance};
use crate::store::KvStore;
use crate::{bolt, kv, version};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tonic::{Request, Response, Status};

/// `snapshotSendBufferSize`.
const PART_OF_A_SNAPSHOT: usize = 32 * 1024;

impl Server {
    fn members(&self) -> Vec<models::Member> {
        self.store.member_list().members
    }

    /// The member that leads, 0 if none is known.
    fn leader(&self) -> u64 {
        let own = self.store.local_member_id();
        let Some(bridge) = &self.bridge else {
            return own;
        };
        if bridge.is_leader() {
            return own;
        }
        let url = bridge.leader_url();
        let leads = |member: &models::Member| url.iter().any(|url| member.peer_urls.contains(url));
        self.members().iter().find(|m| leads(m)).map_or(0, |m| m.id)
    }

    fn only_root<T>(&self, req: &Request<T>) -> Result<(), Status> {
        let caller = caller(req.metadata());
        self.store.read_as(&caller, |j| j.root(), |_| Ok(()))?;
        Ok(())
    }

    /// Who is a member is in `cluster.json`, on every node.
    fn members_are_fixed<R, T>(&self, req: &Request<R>) -> Answer<T> {
        self.only_root(req)?;
        Err(Status::unimplemented(
            "cave-etcd: the members are those the cluster was made with",
        ))
    }
}

fn alarm_type(alarm: &AlarmType) -> pb::AlarmType {
    match alarm {
        AlarmType::None => pb::AlarmType::None,
        AlarmType::Nospace => pb::AlarmType::Nospace,
        AlarmType::Corrupt => pb::AlarmType::Corrupt,
    }
}

fn alarm(alarm: &models::AlarmMember) -> pb::AlarmMember {
    pb::AlarmMember {
        member_id: alarm.member_id,
        alarm: alarm_type(&alarm.alarm).into(),
    }
}

/// The alarms there are.
pub(crate) fn alarms(store: &KvStore) -> Vec<pb::AlarmMember> {
    let get = models::AlarmRequest {
        action: AlarmAction::Get,
        member_id: 0,
        alarm: AlarmType::None,
    };
    store.alarm(&get).alarms.iter().map(alarm).collect()
}

#[tonic::async_trait]
impl Maintenance for Server {
    async fn alarm(&self, req: Request<pb::AlarmRequest>) -> Answer<pb::AlarmResponse> {
        use pb::alarm_request::AlarmAction as Action;
        let caller = caller(req.metadata());
        let req = req.into_inner();
        let ask = models::AlarmRequest {
            action: match req.action() {
                Action::Get => AlarmAction::Get,
                Action::Activate => AlarmAction::Activate,
                Action::Deactivate => AlarmAction::Deactivate,
            },
            member_id: req.member_id,
            alarm: match req.alarm() {
                pb::AlarmType::None => AlarmType::None,
                pb::AlarmType::Nospace => AlarmType::Nospace,
                pb::AlarmType::Corrupt => AlarmType::Corrupt,
            },
        };
        let change = |store: &KvStore| Ok(store.alarm(&ask));
        let found = self.store.read_as(&caller, |j| j.alarm(&ask), change)?;
        let alarms = found.alarms.iter().map(alarm);
        // The answer to a change is what was changed, and to a question what
        // there is of the kind it asks for (`applierV3backend.Alarm`).
        let alarms = match req.action() {
            Action::Get => alarms
                .filter(|a| req.alarm == 0 || a.alarm == req.alarm)
                .collect(),
            _ => vec![pb::AlarmMember {
                member_id: req.member_id,
                alarm: req.alarm,
            }],
        };
        Ok(Response::new(pb::AlarmResponse {
            header: self.header(None),
            alarms,
        }))
    }

    async fn status(&self, req: Request<pb::StatusRequest>) -> Answer<pb::StatusResponse> {
        let caller = caller(req.metadata());
        self.store.read_as(&caller, |j| j.signed_in(), |_| Ok(()))?;
        let (header, size) = (self.header(None), self.store.estimated_db_bytes() as i64);
        let index = self.store.current_revision();
        let leader = self.leader();
        let mut errors: Vec<String> = Vec::new();
        if leader == 0 {
            errors.push("etcdserver: no leader".into());
        }
        errors.extend(alarms(&self.store).iter().map(|a| {
            let name = a.alarm().as_str_name();
            format!("memberID:{} alarm:{name} ", a.member_id)
        }));
        Ok(Response::new(pb::StatusResponse {
            version: self.store.version().etcdserver,
            db_size: size,
            db_size_in_use: size,
            leader,
            raft_index: index,
            raft_applied_index: index,
            raft_term: header.as_ref().map_or(0, |header| header.raft_term),
            errors,
            storage_version: version::storage(),
            downgrade_info: Some(pb::DowngradeInfo::default()),
            header,
            ..Default::default()
        }))
    }

    async fn defragment(
        &self,
        req: Request<pb::DefragmentRequest>,
    ) -> Answer<pb::DefragmentResponse> {
        self.only_root(&req)?;
        self.store.defragment_with_status();
        let header = self.header(None);
        Ok(Response::new(pb::DefragmentResponse { header }))
    }

    async fn hash(&self, req: Request<pb::HashRequest>) -> Answer<pb::HashResponse> {
        self.only_root(&req)?;
        let hash = self.store.hash_kv(0)?;
        Ok(Response::new(pb::HashResponse {
            header: self.header(None),
            hash: hash.hash,
        }))
    }

    async fn hash_kv(&self, req: Request<pb::HashKvRequest>) -> Answer<pb::HashKvResponse> {
        self.only_root(&req)?;
        let hash = self.store.hash_kv(req.into_inner().revision)?;
        Ok(Response::new(pb::HashKvResponse {
            header: self.header(None),
            ..hash
        }))
    }

    type SnapshotStream = ReceiverStream<Result<pb::SnapshotResponse, Status>>;

    async fn snapshot(&self, req: Request<pb::SnapshotRequest>) -> Answer<Self::SnapshotStream> {
        self.only_root(&req)?;
        let store = self.store.clone();
        let file = tokio::task::spawn_blocking(move || store.snapshot_file());
        let file = file.await.map_err(|e| Status::internal(e.to_string()))?;
        let header = self.header(None);
        let (parts, stream) = mpsc::channel(4);
        tokio::spawn(async move {
            // The last part is the SHA-256 of all others.
            let sum = crate::store::sha256(&file);
            let mut remaining = file.len();
            for part in file.chunks(PART_OF_A_SNAPSHOT).chain([sum.as_slice()]) {
                remaining = remaining.saturating_sub(part.len());
                let part = pb::SnapshotResponse {
                    header,
                    remaining_bytes: remaining as u64,
                    blob: part.to_vec(),
                    version: version::storage(),
                };
                if parts.send(Ok(part)).await.is_err() {
                    return;
                }
            }
        });
        Ok(Response::new(ReceiverStream::new(stream)))
    }

    async fn move_leader(
        &self,
        req: Request<pb::MoveLeaderRequest>,
    ) -> Answer<pb::MoveLeaderResponse> {
        self.only_root(&req)?;
        if self.leader() != self.store.local_member_id() {
            return Err(Status::failed_precondition("etcdserver: not leader"));
        }
        let target = req.into_inner().target_id;
        if !self
            .members()
            .iter()
            .any(|m| m.id == target && !m.is_learner)
        {
            return Err(Status::failed_precondition(
                "etcdserver: bad leader transferee",
            ));
        }
        if target != self.leader() {
            return Err(Status::unimplemented(
                "cave-etcd: the leader cannot be chosen",
            ));
        }
        let header = self.header(None);
        Ok(Response::new(pb::MoveLeaderResponse { header }))
    }

    async fn downgrade(&self, req: Request<pb::DowngradeRequest>) -> Answer<pb::DowngradeResponse> {
        self.only_root(&req)?;
        Err(Status::unimplemented("cave-etcd: there is no downgrade"))
    }
}

impl KvStore {
    /// `hashByRev`: the hash of what there is of the keys up to a revision, 0
    /// for the last one. A member of etcd with the same history has the same.
    pub fn hash_kv(&self, revision: i64) -> Result<pb::HashKvResponse, EtcdError> {
        let keys = self.keys();
        let revision = match u64::try_from(revision) {
            Err(_) | Ok(0) => keys.revision,
            Ok(revision) => revision,
        };
        if revision < keys.compacted {
            return Err(EtcdError::RevisionCompacted {
                requested: revision,
                compacted: keys.compacted,
            });
        }
        if revision > keys.revision {
            return Err(EtcdError::CompactionFutureRevision {
                requested: revision,
                current: keys.revision,
            });
        }
        let mut hash = crate::crc32c::Crc32c::new();
        hash.write(b"key");
        // `WriteKeyValue`: what the compaction has left of a key counts while
        // it is what the key has, or if there is no key at all.
        let every_key = Keys::new(b"\0", b"\0");
        let none_is_there = keys.at(every_key, revision).next().is_none();
        for (rev, entry) in keys.history().take_while(|(rev, _)| rev.0 <= revision) {
            if rev.0 <= keys.compacted {
                let is_kept = none_is_there || keys.is_last(*rev, &entry.kv.key, revision);
                if entry.is_delete() || !is_kept {
                    continue;
                }
            }
            let (key, value) = kv::stored(*rev, entry);
            hash.write(&key);
            hash.write(&value);
        }
        Ok(pb::HashKvResponse {
            hash: hash.sum(),
            // etcd has -1 where nothing is compacted yet.
            compact_revision: match keys.compacted {
                0 => -1,
                compacted => compacted as i64,
            },
            hash_revision: revision as i64,
            header: None,
        })
    }

    /// A snapshot as etcd has it, the file of its database.
    pub fn snapshot_file(&self) -> Vec<u8> {
        bolt::file(&bolt::buckets(self))
    }
}

#[tonic::async_trait]
impl Cluster for Server {
    async fn member_add(
        &self,
        req: Request<pb::MemberAddRequest>,
    ) -> Answer<pb::MemberAddResponse> {
        self.members_are_fixed(&req)
    }

    async fn member_remove(
        &self,
        req: Request<pb::MemberRemoveRequest>,
    ) -> Answer<pb::MemberRemoveResponse> {
        self.members_are_fixed(&req)
    }

    async fn member_update(
        &self,
        req: Request<pb::MemberUpdateRequest>,
    ) -> Answer<pb::MemberUpdateResponse> {
        self.members_are_fixed(&req)
    }

    async fn member_promote(
        &self,
        req: Request<pb::MemberPromoteRequest>,
    ) -> Answer<pb::MemberPromoteResponse> {
        self.members_are_fixed(&req)
    }

    async fn member_list(
        &self,
        req: Request<pb::MemberListRequest>,
    ) -> Answer<pb::MemberListResponse> {
        let caller = caller(req.metadata());
        self.store.read_as(&caller, |j| j.signed_in(), |_| Ok(()))?;
        let members = self.members().into_iter().map(|member| pb::Member {
            id: member.id,
            name: member.name,
            peer_ur_ls: member.peer_urls,
            client_ur_ls: member.client_urls,
            is_learner: member.is_learner,
        });
        Ok(Response::new(pb::MemberListResponse {
            header: self.header(None),
            members: members.collect(),
        }))
    }
}
