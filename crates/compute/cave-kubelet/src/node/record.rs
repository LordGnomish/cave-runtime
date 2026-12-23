// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What is written down about a pod, so that a kubelet that is started
//! again goes on where the last one was: `<root>/pods/<uid>/pod.json`.
//!
//! What runs is not taken from here but from the engine. This has what the
//! engine cannot know: the pod itself, for the time in which there is no
//! apiserver, the pauses, and how containers ended that are removed.

use super::state::{ContainerState, Instance, Pause, PodEnd, PodState};
use chrono::{DateTime, Utc};
use k8s_openapi::api::core::v1::Pod;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io;
use std::net::IpAddr;
use std::os::unix::fs::DirBuilderExt;
use std::path::Path;
use uuid::Uuid;

const FILE: &str = "pod.json";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Record {
    pub pod: Pod,
    pub sandbox: Option<Uuid>,
    pub ips: Vec<IpAddr>,
    pub started_at: Option<DateTime<Utc>>,
    pub containers: BTreeMap<String, Kept>,
    pub end: Option<PodEnd>,
    /// All containers were done, and what the pod used was given back.
    pub done: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Kept {
    pub instances: Vec<Instance>,
    pub crash: Option<Pause>,
    pub pull: Option<Pause>,
}

impl Record {
    pub fn of(pod: &Pod, state: &PodState, done: bool) -> Self {
        let kept = |state: &ContainerState| Kept {
            instances: state.instances.clone(),
            crash: state.crash,
            pull: state.pull,
        };
        let containers = state.containers.iter();
        Self {
            pod: pod.clone(),
            sandbox: state.sandbox,
            ips: state.ips.clone(),
            started_at: state.started_at,
            containers: containers
                .map(|(name, c)| (name.clone(), kept(c)))
                .collect(),
            end: state.end.clone(),
            done,
        }
    }

    pub fn state(&self) -> PodState {
        let state = |kept: &Kept| ContainerState {
            instances: kept.instances.clone(),
            crash: kept.crash,
            pull: kept.pull,
            ..Default::default()
        };
        let containers = self.containers.iter();
        PodState {
            sandbox: self.sandbox,
            ips: self.ips.clone(),
            started_at: self.started_at,
            containers: containers
                .map(|(name, c)| (name.clone(), state(c)))
                .collect(),
            end: self.end.clone(),
            ..Default::default()
        }
    }

    /// The record in `folder`; `None` if there is none that can be read.
    pub fn read(folder: &Path) -> Option<Self> {
        let content = std::fs::read(folder.join(FILE)).ok()?;
        match serde_json::from_slice(&content) {
            Ok(record) => Some(record),
            Err(e) => {
                tracing::warn!("{} cannot be read: {e}", folder.join(FILE).display());
                None
            }
        }
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        serde_json::to_vec(self).unwrap_or_default()
    }
}

/// Write a record, completely or not at all.
pub fn write(folder: &Path, content: &[u8]) -> io::Result<()> {
    private_folder(folder)?;
    let new = folder.join(format!("{FILE}.new"));
    std::fs::write(&new, content)?;
    std::fs::File::open(&new)?.sync_data()?;
    std::fs::rename(new, folder.join(FILE))
}

/// Make a folder only root can look into.
pub fn private_folder(folder: &Path) -> io::Result<()> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(folder)
}
