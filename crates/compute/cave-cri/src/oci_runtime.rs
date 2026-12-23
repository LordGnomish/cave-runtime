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

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn program(dir: &Path, name: &str, mode: u32) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, "").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        path
    }

    #[test]
    fn the_first_program_that_is_there_is_taken() {
        let dir = tempfile::tempdir().unwrap();
        let (first, second) = (dir.path().join("a"), dir.path().join("b"));
        std::fs::create_dir(&first).unwrap();
        std::fs::create_dir(&second).unwrap();
        let places = [first.clone(), second.clone()];
        let youki = program(&second, "youki", 0o755);
        assert_eq!(find_in(None, &places).unwrap(), youki);
        // runc counts more than the others, wherever it is.
        program(&first, "crun", 0o755);
        let runc = program(&second, "runc", 0o755);
        assert_eq!(find_in(None, &places).unwrap(), runc);
        // What cannot be run is no program.
        program(&first, "runc", 0o644);
        assert_eq!(find_in(None, &places).unwrap(), runc);
    }

    #[test]
    fn a_missing_runtime_is_an_error_that_says_what_was_looked_for() {
        let dir = tempfile::tempdir().unwrap();
        let places = [dir.path().join("a"), dir.path().join("b")];
        let why = find_in(None, &places).unwrap_err();
        assert!(matches!(why, CriError::Unavailable(_)));
        let why = why.to_string();
        for word in ["runc", "crun", "youki", "/a", "/b", NAMED_BY] {
            assert!(why.contains(word), "{word} is missing in: {why}");
        }
    }

    #[test]
    fn a_runtime_that_is_named_is_taken_or_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let named = program(dir.path(), "my-runtime", 0o755);
        let runc = program(dir.path(), "runc", 0o755);
        let places = [dir.path().to_path_buf()];
        assert_eq!(find_in(Some(named.as_os_str()), &places).unwrap(), named);
        // Never another one than the one that was asked for.
        for bad in ["my-runtime", "-v", "", "/no/such/runtime", "/"] {
            let why = find_in(Some(bad.as_ref()), &places)
                .unwrap_err()
                .to_string();
            assert!(why.contains(NAMED_BY), "{bad:?}: {why}");
        }
        assert_eq!(find_in(None, &places).unwrap(), runc);
    }

    #[test]
    fn the_last_error_of_a_runtime_counts() {
        let log = r#"{"level":"warning","msg":"a remark"}
not json
{"level":"error","msg":"first"}
{"level":"error","msg":"second"}
{"level":"info","msg":"bye"}"#;
        assert_eq!(last_error(log).as_deref(), Some("second"));
        assert_eq!(last_error("nothing"), None);
    }

    /// The state as the three programs print it. The specification has the
    /// first five fields; what follows is their own.
    #[test]
    fn the_state_of_a_container_is_read() {
        let text = r#"{"ociVersion":"1.2.1","id":"c1","pid":4242,"status":"running",
            "bundle":"/b","rootfs":"/b/rootfs","created":"2026-01-02T03:04:05Z","owner":""}"#;
        let state: State = serde_json::from_str(text).unwrap();
        assert_eq!((state.id.as_str(), state.pid), ("c1", 4242));
        assert_eq!(state.status, "running");
        let text = r#"{"ociVersion":"1.0.0","id":"c1","status":"stopped","bundle":"/b"}"#;
        assert_eq!(serde_json::from_str::<State>(text).unwrap().pid, 0);
    }
}
