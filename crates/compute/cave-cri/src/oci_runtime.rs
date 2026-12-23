// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The OCI runtime: the program that puts a process into namespaces and
//! cgroups (`runc`, `crun`, `youki`).
//!
//! cave-cri does not do that itself, see
//! `docs/adr/ADR-RUNTIME-SANDBOX-NO-FFI-001-no-unsafe-kernel-out-of-process-policy.md`.
//! It calls a program with the operations of the OCI runtime specification
//! (`create`, `start`, `state`, `kill`, `delete`) and the few that all
//! three programs add to it.

use std::path::Path;
use std::process::Command;

/// Where programs are looked for besides `PATH`, and the `PATH` an OCI
/// runtime gets.
const PLACES: [&str; 6] = [
    "/usr/local/sbin",
    "/usr/local/bin",
    "/usr/sbin",
    "/usr/bin",
    "/sbin",
    "/bin",
];

/// A call of the OCI runtime `program` that keeps its state in `root`. The
/// environment of this process may hold what is not meant for others, so it
/// is not passed on.
pub(crate) fn command(program: &Path, root: &Path) -> Command {
    let mut command = Command::new(program);
    command
        .env_clear()
        .env("PATH", PLACES.join(":"))
        .current_dir("/")
        .arg("--root")
        .arg(root);
    command
}
