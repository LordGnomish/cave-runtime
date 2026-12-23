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

use crate::error::{CriError, CriResult};
use serde::Deserialize;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

/// The programs that can be the OCI runtime, the first one that is there
/// counts.
const PROGRAMS: [&str; 3] = ["runc", "crun", "youki"];

/// The variable that names another one.
pub const NAMED_BY: &str = "CAVE_OCI_RUNTIME";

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

/// An operation that takes longer than this has failed. They do not wait
/// for the container.
const PATIENCE: Duration = Duration::from_secs(120);

/// The OCI runtime of this computer: the program `CAVE_OCI_RUNTIME` names,
/// or `runc`, `crun` or `youki` from `PATH` and the usual folders.
pub fn find() -> CriResult<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut places: Vec<PathBuf> = std::env::split_paths(&path)
        .filter(|place| place.is_absolute())
        .collect();
    for place in PLACES.map(PathBuf::from) {
        if !places.contains(&place) {
            places.push(place);
        }
    }
    find_in(std::env::var_os(NAMED_BY).as_deref(), &places)
}

fn find_in(named: Option<&OsStr>, places: &[PathBuf]) -> CriResult<PathBuf> {
    if let Some(named) = named {
        let named = Path::new(named);
        return if named.is_absolute() && is_program(named) {
            Ok(named.into())
        } else {
            Err(CriError::Unavailable(format!(
                "{NAMED_BY} is {named:?}, which has to be the absolute path of a program"
            )))
        };
    }
    PROGRAMS
        .iter()
        .flat_map(|name| places.iter().map(move |place| place.join(name)))
        .find(|path| is_program(path))
        .ok_or_else(|| {
            let places: Vec<_> = places.iter().map(|p| p.display().to_string()).collect();
            CriError::Unavailable(format!(
                "there is no OCI runtime. Looked for {} in {}. Install one of them, or name one \
                 with {NAMED_BY}",
                PROGRAMS.join(", "),
                places.join(", ")
            ))
        })
}

fn is_program(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .is_ok_and(|file| file.is_file() && file.permissions().mode() & 0o111 != 0)
}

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

/// The last error in what an OCI runtime logged with one JSON object per
/// line.
pub(crate) fn last_error(log: &str) -> Option<String> {
    let mut found = None;
    for line in log.lines() {
        let Ok(entry) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let is_error = matches!(entry["level"].as_str(), Some("error" | "fatal"));
        if let (true, Some(message)) = (is_error, entry["msg"].as_str()) {
            found = Some(message.to_string());
        }
    }
    found
}

/// The state of a container as the OCI runtime prints it.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct State {
    pub id: String,
    /// `creating`, `created`, `running` and `stopped`, and what the
    /// programs add to that: `paused`.
    pub status: String,
    /// The first process of the container, 0 if there is none.
    #[serde(default)]
    pub pid: u32,
}

/// The OCI runtime with the folder it keeps its state in. All ids that get
/// here are made by this crate, and nothing else from outside becomes an
/// argument.
#[derive(Debug, Clone)]
pub(crate) struct OciRuntime {
    program: PathBuf,
    root: PathBuf,
}

impl OciRuntime {
    pub fn new(program: PathBuf, root: PathBuf) -> Self {
        Self { program, root }
    }

    pub fn program(&self) -> &Path {
        &self.program
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn command(&self) -> tokio::process::Command {
        command(&self.program, &self.root).into()
    }

    async fn call(&self, args: &[&OsStr]) -> CriResult<Vec<u8>> {
        let operation = args[0].to_string_lossy().into_owned();
        let failed = |why: String| {
            CriError::Runtime(format!("{} {operation}: {why}", self.program.display()))
        };
        let mut command = self.command();
        command
            .args(["--log-format", "json"])
            .args(args)
            .stdin(Stdio::null())
            .kill_on_drop(true);
        let output = tokio::time::timeout(PATIENCE, command.output())
            .await
            .map_err(|_| failed(format!("no answer within {} seconds", PATIENCE.as_secs())))?
            .map_err(|e| failed(e.to_string()))?;
        if output.status.success() {
            return Ok(output.stdout);
        }
        let said = String::from_utf8_lossy(&output.stderr);
        Err(failed(last_error(&said).unwrap_or_else(|| {
            format!("{}: {}", output.status, said.trim())
        })))
    }

    /// The state of a container, `None` if the OCI runtime does not know it.
    pub async fn state(&self, id: &str) -> CriResult<Option<State>> {
        match self.call(&["state".as_ref(), id.as_ref()]).await {
            Ok(text) => serde_json::from_slice(&text)
                .map(Some)
                .map_err(|e| CriError::Runtime(format!("the state of {id} cannot be read: {e}"))),
            // All three keep a folder per container.
            Err(_) if !self.root.join(id).exists() => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// The states of all containers. Not every program has this operation.
    pub async fn list(&self) -> CriResult<Vec<State>> {
        let args = ["list", "--format", "json"].map(OsStr::new);
        let text = self.call(&args).await?;
        // `null` if there is none.
        serde_json::from_slice::<Option<Vec<State>>>(&text)
            .map(Option::unwrap_or_default)
            .map_err(|e| CriError::Runtime(format!("the list of containers cannot be read: {e}")))
    }

    pub async fn start(&self, id: &str) -> CriResult<()> {
        self.call(&["start", id].map(OsStr::new)).await.map(drop)
    }

    pub async fn kill(&self, id: &str, signal: i32) -> CriResult<()> {
        let signal = signal.to_string();
        let args = ["kill", id, &signal].map(OsStr::new);
        self.call(&args).await.map(drop)
    }

    pub async fn pause(&self, id: &str) -> CriResult<()> {
        self.call(&["pause", id].map(OsStr::new)).await.map(drop)
    }

    pub async fn resume(&self, id: &str) -> CriResult<()> {
        self.call(&["resume", id].map(OsStr::new)).await.map(drop)
    }

    /// End a container if it runs, and forget it. One that is not known is
    /// no error.
    pub async fn delete(&self, id: &str) -> CriResult<()> {
        let args = ["delete", "--force", id].map(OsStr::new);
        match self.call(&args).await {
            Err(_) if !self.root.join(id).exists() => Ok(()),
            result => result.map(drop),
        }
    }

    /// Change the limits to those in `file` (`LinuxResources` of the
    /// runtime specification).
    pub async fn update(&self, id: &str, file: &Path) -> CriResult<()> {
        let args = [
            "update".as_ref(),
            "--resources".as_ref(),
            file.as_os_str(),
            id.as_ref(),
        ];
        self.call(&args).await.map(drop)
    }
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

    /// A script that answers like an OCI runtime. Another process writes it:
    /// a program cannot be started as long as somebody has it open for
    /// writing, and that would be every process that another test starts at
    /// the same moment.
    fn stand_in(dir: &Path, script: &str) -> OciRuntime {
        let path = dir.join("runtime.sh");
        let written = Command::new("/bin/sh")
            .args(["-c", "printf '%s\\n' \"$1\" >\"$0\" && chmod 755 \"$0\""])
            .arg(&path)
            .arg(format!("#!/bin/sh\n{script}"))
            .status();
        assert!(written.unwrap().success());
        let root = dir.join("state");
        std::fs::create_dir_all(&root).unwrap();
        OciRuntime::new(path, root)
    }

    /// `--root <state> --log-format json <operation> <id>`.
    #[tokio::test]
    async fn an_operation_is_a_call_with_nothing_else_in_it() {
        let dir = tempfile::tempdir().unwrap();
        let said = dir.path().join("said");
        let script = format!("echo \"$@\" >{0}; env >>{0}", said.display());
        let runtime = stand_in(dir.path(), &script);
        runtime.kill("c1", 37).await.unwrap();
        let text = std::fs::read_to_string(&said).unwrap();
        let (call, env) = text.split_once('\n').unwrap();
        let root = runtime.root().display();
        assert_eq!(call, format!("--root {root} --log-format json kill c1 37"));
        let names: Vec<&str> = env.lines().filter_map(|l| l.split('=').next()).collect();
        assert!(names.contains(&"PATH"));
        assert!(
            !names.contains(&"HOME") && !names.contains(&"CARGO"),
            "{names:?}"
        );
    }

    #[tokio::test]
    async fn a_container_that_is_not_known_has_no_state() {
        let dir = tempfile::tempdir().unwrap();
        let error = r#"echo '{"level":"error","msg":"container does not exist"}' >&2; exit 1"#;
        let runtime = stand_in(dir.path(), error);
        assert!(runtime.state("c1").await.unwrap().is_none());
        runtime.delete("c1").await.unwrap();
        // If there is something, the error counts.
        std::fs::create_dir(runtime.root().join("c1")).unwrap();
        let why = runtime.state("c1").await.unwrap_err().to_string();
        assert!(why.contains("state: container does not exist"), "{why}");
        assert!(runtime.delete("c1").await.is_err() && runtime.start("c1").await.is_err());

        // One that says nothing, and one that is not there any more.
        let why = stand_in(dir.path(), "echo oops >&2; exit 5");
        let why = why.start("c1").await.unwrap_err().to_string();
        assert!(
            why.contains("exit status: 5") && why.contains("oops"),
            "{why}"
        );
        std::fs::remove_file(runtime.program()).unwrap();
        let why = runtime.start("c1").await.unwrap_err().to_string();
        assert!(why.contains("runtime.sh"), "{why}");
    }

    #[tokio::test]
    async fn a_list_can_be_empty() {
        let dir = tempfile::tempdir().unwrap();
        assert!(stand_in(dir.path(), "echo null")
            .list()
            .await
            .unwrap()
            .is_empty());
        let one = r#"echo '[{"id":"c1","status":"running","pid":5}]'"#;
        let list = stand_in(dir.path(), one).list().await.unwrap();
        assert_eq!((list.len(), list[0].id.as_str(), list[0].pid), (1, "c1", 5));
        assert!(stand_in(dir.path(), "echo c1 running")
            .list()
            .await
            .is_err());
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
