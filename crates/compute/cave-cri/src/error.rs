// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Error types for cave-cri.

use thiserror::Error;

#[derive(Debug, Error)]
pub enum CriError {
    #[error("container not found: {0}")]
    NotFound(String),

    #[error("invalid container state: {0}")]
    InvalidState(String),

    #[error("namespace error: {0}")]
    Namespace(String),

    #[error("cgroup error: {0}")]
    Cgroup(String),

    #[error("registry error: {0}")]
    Registry(String),

    #[error("rootfs error: {0}")]
    Rootfs(String),

    #[error("runtime error: {0}")]
    Runtime(String),

    #[error("image error: {0}")]
    Image(String),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("sandbox error: {0}")]
    Sandbox(String),

    #[error("snapshot error: {0}")]
    Snapshot(String),

    #[error("network error: {0}")]
    Network(String),

    #[error("exec error: {0}")]
    Exec(String),

    /// Containers cannot run on this computer the way it is.
    #[error("no container can run here: {0}")]
    Unavailable(String),

    /// This crate cannot do it, wherever it runs.
    #[error("not supported yet: {0}")]
    Unsupported(String),
}

pub type CriResult<T> = Result<T, CriError>;

/// `err` followed by its sources. Libraries such as `tar` and `reqwest` put
/// the reason of a failure into the source of the error they return.
pub(crate) fn error_chain(err: &dyn std::error::Error) -> String {
    let mut text = err.to_string();
    let mut source = err.source();
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}
