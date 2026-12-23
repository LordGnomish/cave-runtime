// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What can go wrong, in words an operator can act on.

use std::net::IpAddr;
use std::path::PathBuf;

pub type Result<T> = std::result::Result<T, NetworkError>;

#[derive(Debug, thiserror::Error)]
pub enum NetworkError {
    #[error("the settings of the pod network are not usable: {0}")]
    Settings(String),

    #[error("the pod cannot be attached: {0}")]
    BadPod(String),

    #[error("no free address in the pod range {range}: all {capacity} are in use")]
    RangeUsedUp { range: String, capacity: u64 },

    #[error("the id {id} already belongs to pod {pod}")]
    IdInUse { id: String, pod: String },

    #[error("port {port} of the node already leads to pod {pod}")]
    PortInUse { port: String, pod: String },

    #[error("the folder {0} is in use by another process that runs the pod network")]
    FolderInUse(PathBuf),

    #[error("the address file {path} cannot be read: {reason}; it is left as it is")]
    BadFile { path: PathBuf, reason: String },

    #[error("{what}: {source}")]
    Io {
        what: String,
        source: std::io::Error,
    },

    #[error("the program {name} is not installed (looked in {looked_in}); it comes with the package {package}")]
    ProgramMissing {
        name: String,
        package: &'static str,
        looked_in: String,
    },

    #[error("{command} failed: {message}")]
    Program { command: String, message: String },

    #[error("{command} did not end within {seconds} seconds and was stopped")]
    ProgramTimeout { command: String, seconds: u64 },

    #[error("a program of an earlier run still runs and cannot be ended; it reads {0}")]
    ProgramStillRuns(PathBuf),

    #[error("the network namespace {path} is not usable: {reason}")]
    Namespace { path: PathBuf, reason: String },

    #[error("the pod range {range} overlaps with a network of this node ({route}); choose another range")]
    RangeOverlaps { range: String, route: String },

    #[error("an interface called {name} exists and is not ours: {reason}")]
    ForeignInterface { name: String, reason: String },

    #[error("pods still run with other pod ranges than these: {0}; remove them before the range is changed")]
    AddressesOutsideRange(String),

    #[error("the pod range is still in use on the bridge, by {0}, and the CNI plugins would give out the same addresses; attach the pod again when they are gone")]
    RangeOnBridge(String),

    #[error("{pods} pods are still attached")]
    StillInUse { pods: usize },

    #[error("nothing is known of pod {0} here")]
    UnknownPod(String),

    #[error("this node cannot answer for these pods: {0}")]
    NotAnswered(String),

    #[error("the pod network was removed from this node; open it again")]
    Removed,

    #[error("CNI configuration in {path}: {reason}")]
    CniConfig { path: PathBuf, reason: String },

    #[error("the CNI plugin {plugin} is not in {looked_in}")]
    CniPluginMissing { plugin: String, looked_in: String },

    #[error("the CNI plugin {plugin} failed on {command}: {message}")]
    CniPlugin {
        plugin: String,
        command: &'static str,
        message: String,
    },

    #[error("{first}; undoing it failed too: {second}")]
    UndoFailed {
        first: Box<NetworkError>,
        second: Box<NetworkError>,
    },

    #[error("the pod network stopped in the middle of a call: {0}")]
    Internal(String),
}

impl NetworkError {
    pub(crate) fn io(what: impl Into<String>) -> impl FnOnce(std::io::Error) -> Self {
        let what = what.into();
        move |source| Self::Io { what, source }
    }

    pub(crate) fn no_family(address: IpAddr) -> Self {
        let family = if address.is_ipv4() { "IPv4" } else { "IPv6" };
        Self::BadPod(format!(
            "a port on {address} needs a pod with an {family} address, and there is no {family} pod range"
        ))
    }
}
