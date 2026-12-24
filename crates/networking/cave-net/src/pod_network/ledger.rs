// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The keeper of the addresses: which pod has which address, in a file.
//!
//! The file is written before anybody hears of a change, as a new file that
//! takes the place of the old one, so a crash leaves either the state before
//! or the state after. An address is free only when its entry is gone.

use super::cni::Record;
use super::error::{NetworkError, Result};
use super::range::Range;
use super::types::{Attachment, AttachmentState, Pod, Provider};
use rustix::fs::{flock, FlockOperation};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::net::IpAddr;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

const FILE: &str = "pod-network.json";
const LOCK: &str = "pod-network.lock";
const FILE_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Entry {
    #[serde(flatten)]
    pub(crate) attachment: Attachment,
    /// What a CNI plugin has to be told again when the pod goes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) cni: Option<Record>,
}

impl Entry {
    pub(crate) fn id(&self) -> &str {
        &self.attachment.pod.container_id
    }

    pub(crate) fn is_on_bridge(&self) -> bool {
        self.attachment.provider == Provider::Bridge
    }

    /// An id stays with the pod it was first used for.
    pub(crate) fn check_owner(&self, pod: &Pod) -> Result<()> {
        let owner = &self.attachment.pod;
        if owner.uid == pod.uid && owner.full_name() == pod.full_name() {
            return Ok(());
        }
        Err(NetworkError::IdInUse {
            id: self.id().into(),
            pod: owner.full_name(),
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Contents {
    version: u32,
    entries: BTreeMap<String, Entry>,
    last: LastGiven,
    /// A number of its own for each data folder.
    #[serde(default)]
    owner: String,
    /// Goes up with every change, from one at the start; not in the file.
    #[serde(skip)]
    revision: u64,
}

/// The address that was given out last, for each family.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct LastGiven {
    #[serde(default)]
    ipv4: Option<IpAddr>,
    #[serde(default)]
    ipv6: Option<IpAddr>,
}

impl LastGiven {
    fn of(&mut self, range: &Range) -> &mut Option<IpAddr> {
        if range.is_ipv4() {
            &mut self.ipv4
        } else {
            &mut self.ipv6
        }
    }
}

#[derive(Debug)]
pub(crate) struct Ledger {
    path: PathBuf,
    /// Held only to look or to exchange, never while the disk is written.
    contents: Mutex<Contents>,
    /// One change after the other.
    writing: Mutex<()>,
    /// Held as long as this keeper lives; the kernel lets go of it when the
    /// process ends, however it ends.
    _lock: File,
}

impl Ledger {
    pub(crate) fn open(dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(dir)
            .map_err(NetworkError::io(format!("create {}", dir.display())))?;
        let lock_path = dir.join(LOCK);
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(&lock_path)
            .map_err(NetworkError::io(format!("open {}", lock_path.display())))?;
        lock_soon(&lock).map_err(|e| {
            if e == rustix::io::Errno::WOULDBLOCK {
                NetworkError::FolderInUse(dir.into())
            } else {
                NetworkError::Io {
                    what: format!("lock {}", lock_path.display()),
                    source: e.into(),
                }
            }
        })?;
        let path = dir.join(FILE);
        let mut contents = read(&path)?;
        if contents.owner.is_empty() {
            contents.owner = uuid::Uuid::new_v4().simple().to_string();
            write_whole(&path, &contents).map_err(NetworkError::io(format!(
                "write the addresses to {}",
                path.display()
            )))?;
        }
        Ok(Self {
            path,
            contents: Mutex::new(contents),
            writing: Mutex::default(),
            _lock: lock,
        })
    }

    #[cfg(test)]
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn get(&self, id: &str) -> Option<Entry> {
        self.contents().entries.get(id).cloned()
    }

    pub(crate) fn entries(&self) -> Vec<Entry> {
        self.contents().entries.values().cloned().collect()
    }

    pub(crate) fn revision(&self) -> u64 {
        self.contents().revision
    }

    pub(crate) fn snapshot(&self) -> (u64, Vec<Entry>) {
        let contents = self.contents();
        (
            contents.revision,
            contents.entries.values().cloned().collect(),
        )
    }

    /// Gives a pod its addresses, one of each range, and takes note of its
    /// ports. A pod that has an entry keeps its addresses; its ports and its
    /// namespace are brought up to date. With CNI plugins there are no ranges,
    /// and the addresses come later.
    pub(crate) fn reserve(
        &self,
        pod: &Pod,
        netns: &Path,
        interface: &str,
        ranges: &[Range],
        cni: Option<Record>,
    ) -> Result<Entry> {
        let provider = match &cni {
            Some(record) => Provider::Cni(record.network.name.clone()),
            None => Provider::Bridge,
        };
        self.change(|contents| {
            let id = &pod.container_id;
            let had = contents.entries.get(id).cloned();
            if let Some(had) = &had {
                had.check_owner(pod)?;
            }
            for other in contents.entries.values().filter(|e| e.id() != id) {
                let other = &other.attachment.pod;
                for port in &pod.ports {
                    if other.ports.iter().any(|p| p.clashes_with(port)) {
                        return Err(NetworkError::PortInUse {
                            port: format!("{}/{}", port.host_port, port.protocol),
                            pod: other.full_name(),
                        });
                    }
                }
            }
            let attachment = match had {
                Some(had) => Attachment {
                    pod: pod.clone(),
                    netns: netns.into(),
                    interface: interface.into(),
                    provider,
                    state: AttachmentState::Attaching,
                    ..had.attachment
                },
                None => {
                    let addresses = contents.pick_addresses(ranges)?;
                    Attachment {
                        pod: pod.clone(),
                        netns: netns.into(),
                        interface: interface.into(),
                        addresses,
                        gateways: ranges.iter().map(Range::gateway).collect(),
                        provider,
                        state: AttachmentState::Attaching,
                    }
                }
            };
            let entry = Entry { attachment, cni };
            contents.entries.insert(id.clone(), entry.clone());
            Ok(entry)
        })
    }

    /// Changes the entry of a pod; `false` when it has none.
    pub(crate) fn update(&self, id: &str, change: impl FnOnce(&mut Entry)) -> Result<bool> {
        self.change(|contents| match contents.entries.get_mut(id) {
            Some(entry) => {
                change(entry);
                Ok(true)
            }
            None => Ok(false),
        })
    }

    /// Forgets a pod, which frees its addresses; `false` when it was unknown.
    pub(crate) fn free(&self, id: &str) -> Result<bool> {
        self.change(|contents| Ok(contents.entries.remove(id).is_some()))
    }

    /// Works on a copy that counts only once it is on the disk.
    fn change<T>(&self, work: impl FnOnce(&mut Contents) -> Result<T>) -> Result<T> {
        let _turn = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
        let mut next = self.contents().clone();
        let answer = work(&mut next)?;
        next.revision += 1;
        self.write(&next)?;
        *self.contents() = next;
        Ok(answer)
    }

    fn write(&self, contents: &Contents) -> Result<()> {
        write_whole(&self.path, contents).map_err(NetworkError::io(format!(
            "write the addresses to {}",
            self.path.display()
        )))
    }

    /// Notes that a pod is going. This counts also when it cannot be written:
    /// the addresses stay taken either way, and a pod must be able to go when
    /// the disk is full.
    pub(crate) fn mark_going(&self, id: &str) {
        let _turn = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
        let mut next = self.contents().clone();
        let Some(entry) = next.entries.get_mut(id) else {
            return;
        };
        entry.attachment.state = AttachmentState::Detaching;
        next.revision += 1;
        if let Err(error) = self.write(&next) {
            tracing::warn!(%error, id, "it is not on the disk that this pod is going");
        }
        *self.contents() = next;
    }

    /// Tells this folder from every other one.
    pub(crate) fn owner(&self) -> String {
        self.contents().owner.clone()
    }

    /// A thread that stopped in the middle of a change left the old contents,
    /// so they are good.
    fn contents(&self) -> MutexGuard<'_, Contents> {
        self.contents.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Contents {
    fn pick_addresses(&mut self, ranges: &[Range]) -> Result<Vec<ipnet::IpNet>> {
        let taken: HashSet<IpAddr> = self
            .entries
            .values()
            .flat_map(|e| e.attachment.pod_ips())
            .collect();
        let mut addresses = Vec::new();
        for range in ranges {
            let last = self.last.of(range);
            let address = range.next_free(*last, |a| taken.contains(&a))?;
            *last = Some(address);
            addresses.push(range.with_prefix(address));
        }
        Ok(addresses)
    }
}

/// Tries for a moment: a process that was just killed may have been starting a
/// program, which holds a copy of the lock until it runs.
fn lock_soon(file: &File) -> rustix::io::Result<()> {
    for _ in 0..200 {
        match flock(file, FlockOperation::NonBlockingLockExclusive) {
            Err(rustix::io::Errno::WOULDBLOCK) => {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            other => return other,
        }
    }
    flock(file, FlockOperation::NonBlockingLockExclusive)
}

/// Reads a file that `write_whole` has written; nothing when there is none.
pub(crate) fn read_whole<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    let bad = |reason: String| NetworkError::BadFile {
        path: path.into(),
        reason,
    };
    match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text)
            .map(Some)
            .map_err(|e| bad(e.to_string())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(bad(e.to_string())),
    }
}

fn read(path: &Path) -> Result<Contents> {
    let bad = |reason: String| NetworkError::BadFile {
        path: path.into(),
        reason,
    };
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Contents {
                version: FILE_VERSION,
                entries: BTreeMap::new(),
                last: LastGiven::default(),
                owner: String::new(),
                revision: 1,
            })
        }
        Err(e) => return Err(bad(e.to_string())),
    };
    let value: serde_json::Value = serde_json::from_str(&text).map_err(|e| bad(e.to_string()))?;
    let version = value.get("version").and_then(|v| v.as_u64());
    if version != Some(u64::from(FILE_VERSION)) {
        return Err(bad(match version {
            Some(v) => format!("it has version {v}, this program knows version {FILE_VERSION}"),
            None => "it has no version".into(),
        }));
    }
    let mut contents: Contents = serde_json::from_value(value).map_err(|e| bad(e.to_string()))?;
    contents.revision = 1;
    Ok(contents)
}

/// Puts a new file in the place of the old one, in one step.
pub(crate) fn write_whole(path: &Path, contents: &impl Serialize) -> std::io::Result<()> {
    let new = path.with_extension("json.new");
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(&new)?;
    file.write_all(&serde_json::to_vec_pretty(contents)?)?;
    file.sync_all()?;
    std::fs::rename(&new, path)?;
    match path.parent() {
        Some(dir) => File::open(dir)?.sync_all(),
        None => Ok(()),
    }
}
