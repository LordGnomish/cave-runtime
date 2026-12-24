// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Error types for cave-etcd.

use thiserror::Error;

#[derive(Debug, Error)]
pub enum EtcdError {
    #[error("key not found: {0}")]
    KeyNotFound(String),

    #[error("revision compacted: requested {requested}, compacted at {compacted}")]
    RevisionCompacted { requested: u64, compacted: u64 },

    #[error("lease not found: {0}")]
    LeaseNotFound(i64),

    #[error("lease expired: {0}")]
    LeaseExpired(i64),

    #[error("compare failed: key {0}")]
    CompareFailed(String),

    #[error("watch cancelled: {0}")]
    WatchCancelled(String),

    #[error("internal error: {0}")]
    Internal(String),

    #[error("auth not enabled")]
    AuthNotEnabled,

    #[error("user already exists: {0}")]
    UserAlreadyExists(String),

    #[error("user not found: {0}")]
    UserNotFound(String),

    #[error("role already exists: {0}")]
    RoleAlreadyExists(String),

    #[error("role not found: {0}")]
    RoleNotFound(String),

    /// The name or the password is wrong; which one is not said.
    #[error("authentication failed, invalid user ID or password")]
    InvalidPassword,

    #[error("password is longer than 72 bytes")]
    PasswordTooLong,

    #[error("root user does not exist")]
    RootUserNotExist,

    #[error("root user does not have root role")]
    RootRoleNotExist,

    /// Users and roles do not go through Raft yet.
    #[error("users and roles are kept by one node: authentication cannot be enabled in a cluster")]
    AuthOfOneNode,

    /// The bridge takes plain puts and deletes of text; the text says what it
    /// does not take.
    #[error("cave-etcd: {0} not go through Raft yet, and this cluster has several nodes")]
    OfOneNode(&'static str),

    #[error("too many requests")]
    TooManyRequests,

    #[error("key is not provided")]
    EmptyKey,

    #[error("value is provided")]
    ValueProvided,

    #[error("lease is provided")]
    LeaseProvided,

    #[error("duplicate key given in txn request")]
    DuplicateKey,

    #[error("invalid sort option")]
    InvalidSortOption,

    #[error("request is too large")]
    RequestTooLarge,

    /// Bytes in a request that cannot be read; the text says which.
    #[error("{0}")]
    InvalidBytes(&'static str),

    #[error("user name is empty")]
    UserEmpty,

    #[error("role name is empty")]
    RoleEmpty,

    #[error("invalid auth management")]
    InvalidAuthMgmt,

    #[error("revision of auth store is old")]
    AuthOldRevision,

    #[error("permission is not granted to the role")]
    PermissionNotGranted,

    #[error("permission denied")]
    PermissionDenied,

    #[error("member not found: {0}")]
    MemberNotFound(u64),

    #[error("invalid token")]
    InvalidToken,

    #[error("role not granted to user")]
    RoleNotGranted,

    #[error("too many ops in transaction: {ops} > max {max}")]
    TooManyTxnOps { ops: usize, max: usize },

    // ── v3.6: raft membership / joint consensus ──────────────────────────────
    #[error("member is not a learner: {0}")]
    MemberNotLearner(u64),

    #[error("learner not ready for promotion: {0}")]
    LearnerNotReady(u64),

    #[error("joint consensus already in progress")]
    JointConfigInProgress,

    #[error("no joint consensus in progress")]
    NoJointConfig,

    #[error("would break voting quorum")]
    WouldBreakQuorum,

    // ── v3.6: lease ──────────────────────────────────────────────────────────
    #[error("invalid lease ttl: {0}")]
    InvalidLeaseTtl(i64),

    #[error("lease already exists: {0}")]
    LeaseAlreadyExists(i64),

    #[error("lease ttl too large: {0}")]
    LeaseTtlTooLarge(i64),

    // ── v3.6: compaction ─────────────────────────────────────────────────────
    #[error("compaction revision {requested} exceeds current revision {current}")]
    CompactionFutureRevision { requested: u64, current: u64 },

    // ── v3.6: snapshot ───────────────────────────────────────────────────────
    #[error("snapshot checksum mismatch: expected {expected}, got {actual}")]
    SnapshotChecksumMismatch { expected: String, actual: String },

    #[error("snapshot decode error: {0}")]
    SnapshotDecode(String),

    // ── v3.6: watch ─────────────────────────────────────────────────────────
    #[error("watch not found: {0}")]
    WatchNotFound(i64),

    // ── v3.6 deeper-002: raft / read consistency ───────────────────────────
    #[error("not leader: current_term={term}, leader={leader:?}")]
    NotLeader { term: u64, leader: Option<u64> },

    #[error("leader lease expired: granted_at={granted_at}, ttl_ms={ttl_ms}")]
    LeaderLeaseExpired { granted_at: i64, ttl_ms: u64 },

    #[error("read index timeout: index={index}, applied={applied}")]
    ReadIndexTimeout { index: u64, applied: u64 },

    #[error("quorum lost: required={required}, healthy={healthy}")]
    QuorumLost { required: usize, healthy: usize },

    #[error("pre-vote rejected: reason={0}")]
    PreVoteRejected(String),
}

pub type EtcdResult<T> = Result<T, EtcdError>;

/// The gRPC status codes etcd answers with here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrpcCode {
    InvalidArgument = 3,
    NotFound = 5,
    PermissionDenied = 7,
    ResourceExhausted = 8,
    FailedPrecondition = 9,
    OutOfRange = 11,
    Unauthenticated = 16,
}

impl GrpcCode {
    /// The name, as Go's `codes.Code` prints it.
    pub fn name(self) -> &'static str {
        match self {
            Self::InvalidArgument => "InvalidArgument",
            Self::NotFound => "NotFound",
            Self::PermissionDenied => "PermissionDenied",
            Self::ResourceExhausted => "ResourceExhausted",
            Self::FailedPrecondition => "FailedPrecondition",
            Self::OutOfRange => "OutOfRange",
            Self::Unauthenticated => "Unauthenticated",
        }
    }

    /// `HTTPStatusFromCode` in `runtime/errors.go` of grpc-gateway v2
    /// (BSD-3-Clause), which is in front of etcd's HTTP API.
    pub fn http_status(self) -> u16 {
        match self {
            Self::InvalidArgument | Self::FailedPrecondition | Self::OutOfRange => 400,
            Self::Unauthenticated => 401,
            Self::PermissionDenied => 403,
            Self::NotFound => 404,
            Self::ResourceExhausted => 429,
        }
    }
}

impl EtcdError {
    /// Code and text of an error of keys, users, permissions, leases and
    /// revisions, from `api/v3rpc/rpctypes/error.go` of etcd v3.6.10. The other
    /// errors have none of etcd's yet.
    pub fn grpc(&self) -> Option<(GrpcCode, &'static str)> {
        use GrpcCode::*;
        Some(match self {
            Self::RootUserNotExist => (FailedPrecondition, "etcdserver: root user does not exist"),
            Self::RootRoleNotExist => (
                FailedPrecondition,
                "etcdserver: root user does not have root role",
            ),
            Self::UserAlreadyExists(_) => {
                (FailedPrecondition, "etcdserver: user name already exists")
            }
            Self::UserEmpty => (InvalidArgument, "etcdserver: user name is empty"),
            Self::UserNotFound(_) => (FailedPrecondition, "etcdserver: user name not found"),
            Self::RoleAlreadyExists(_) => {
                (FailedPrecondition, "etcdserver: role name already exists")
            }
            Self::RoleNotFound(_) => (FailedPrecondition, "etcdserver: role name not found"),
            Self::RoleEmpty => (InvalidArgument, "etcdserver: role name is empty"),
            Self::InvalidPassword => (
                InvalidArgument,
                "etcdserver: authentication failed, invalid user ID or password",
            ),
            Self::PermissionDenied => (PermissionDenied, "etcdserver: permission denied"),
            Self::RoleNotGranted => (
                FailedPrecondition,
                "etcdserver: role is not granted to the user",
            ),
            Self::PermissionNotGranted => (
                FailedPrecondition,
                "etcdserver: permission is not granted to the role",
            ),
            Self::AuthNotEnabled => (
                FailedPrecondition,
                "etcdserver: authentication is not enabled",
            ),
            Self::InvalidToken => (Unauthenticated, "etcdserver: invalid auth token"),
            Self::InvalidAuthMgmt => (InvalidArgument, "etcdserver: invalid auth management"),
            Self::AuthOldRevision => (InvalidArgument, "etcdserver: revision of auth store is old"),
            Self::LeaseNotFound(_) => (NotFound, "etcdserver: requested lease not found"),
            Self::LeaseAlreadyExists(_) => (FailedPrecondition, "etcdserver: lease already exists"),
            Self::LeaseTtlTooLarge(_) => (OutOfRange, "etcdserver: too large lease TTL"),
            Self::TooManyRequests => (ResourceExhausted, "etcdserver: too many requests"),
            Self::RevisionCompacted { .. } => (
                OutOfRange,
                "etcdserver: mvcc: required revision has been compacted",
            ),
            Self::CompactionFutureRevision { .. } => (
                OutOfRange,
                "etcdserver: mvcc: required revision is a future revision",
            ),
            Self::EmptyKey => (InvalidArgument, "etcdserver: key is not provided"),
            Self::KeyNotFound(_) => (InvalidArgument, "etcdserver: key not found"),
            Self::ValueProvided => (InvalidArgument, "etcdserver: value is provided"),
            Self::LeaseProvided => (InvalidArgument, "etcdserver: lease is provided"),
            Self::TooManyTxnOps { .. } => (
                InvalidArgument,
                "etcdserver: too many operations in txn request",
            ),
            Self::DuplicateKey => (
                InvalidArgument,
                "etcdserver: duplicate key given in txn request",
            ),
            Self::InvalidSortOption => (InvalidArgument, "etcdserver: invalid sort option"),
            Self::RequestTooLarge => (InvalidArgument, "etcdserver: request is too large"),
            // What etcd's gateway says there is about Go's decoder.
            Self::InvalidBytes(text) => (InvalidArgument, text),
            _ => return None,
        })
    }
}
