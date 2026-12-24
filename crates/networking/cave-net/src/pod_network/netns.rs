// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The network namespace of a pod, held open while something is done to it.

use super::error::{NetworkError, Result};
use rustix::thread::{move_into_link_name_space, LinkNameSpaceType};
use std::fs::{File, OpenOptions};
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

pub(crate) struct NetNs {
    path: PathBuf,
    file: File,
}

impl NetNs {
    pub(crate) fn open(path: &Path) -> Result<Self> {
        let bad = |reason: String| NetworkError::Namespace {
            path: path.into(),
            reason,
        };
        // Without waiting: to open a pipe would take until somebody writes to it.
        let without_waiting = rustix::fs::OFlags::NONBLOCK.bits() as i32;
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(without_waiting)
            .open(path)
            .map_err(|e| bad(e.to_string()))?;
        let identity = |file: &File| file.metadata().map(|m| (m.dev(), m.ino()));
        let own = File::open("/proc/thread-self/ns/net").map_err(|e| bad(e.to_string()))?;
        if identity(&file).map_err(|e| bad(e.to_string()))?
            == identity(&own).map_err(|e| bad(e.to_string()))?
        {
            return Err(bad("it is the network of the node itself".into()));
        }
        let ns = Self {
            path: path.into(),
            file,
        };
        ns.inside(|| Ok(()))?;
        Ok(ns)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Tells this namespace from every other one, also from one that has its
    /// number after the next start of the machine.
    pub(crate) fn identity(&self) -> Result<String> {
        let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
            .map_err(NetworkError::io("read the id of this start of the kernel"))?;
        let number = self
            .file
            .metadata()
            .map_err(NetworkError::io(format!("look at {}", self.path.display())))?;
        Ok(format!("{}/{}/{}", boot.trim(), number.dev(), number.ino()))
    }

    /// A path by which programs that run now find the namespace, also when
    /// something else is put at the path it was opened by.
    pub(crate) fn path_for_programs(&self) -> String {
        format!("/proc/{}/fd/{}", std::process::id(), self.file.as_raw_fd())
    }

    /// Does something in a thread that has moved into the namespace. Programs
    /// started there run there. The thread ends with the work, so no other
    /// work of this process ever runs in the network of a pod.
    pub(crate) fn inside<T: Send>(&self, work: impl FnOnce() -> Result<T> + Send) -> Result<T> {
        std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    move_into_link_name_space(self.file.as_fd(), Some(LinkNameSpaceType::Network))
                        .map_err(|e| NetworkError::Namespace {
                            path: self.path.clone(),
                            reason: match e {
                                rustix::io::Errno::INVAL => "it is not a network namespace".into(),
                                rustix::io::Errno::PERM => {
                                    "entering it needs root or CAP_SYS_ADMIN".into()
                                }
                                e => e.to_string(),
                            },
                        })?;
                    work()
                })
                .join()
                .unwrap_or_else(|_| {
                    Err(NetworkError::Internal(
                        "a thread in the namespace of a pod".into(),
                    ))
                })
        })
    }
}
