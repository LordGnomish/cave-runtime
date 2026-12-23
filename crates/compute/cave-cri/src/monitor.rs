// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The monitor: a small process that stays with one container.
//!
//! An OCI runtime makes a container and goes away again. Somebody has to
//! take the output of the container and to wait for its end, and it cannot
//! be cave-runtime itself: containers go on while that is restarted. The
//! known answer is a process per container (conmon, the shim of
//! containerd), and this is one.
//!
//! It is the program that wants the container under another name,
//! `cave-runtime container-monitor <folder>`, so nothing else has to be
//! installed and both always fit together. A program gets there with one
//! call at the top of its `main`, [`run_if_requested`].
//!
//! # What it does
//!
//! 1. It begins a session of its own, takes the signals that end other
//!    programs and does nothing with them, and locks the folder.
//! 2. It declares itself the sub-reaper of what it starts, opens the log,
//!    and calls the OCI runtime with `create`. The output of the container
//!    are two pipes to the monitor.
//! 3. It writes `created.json`, or `failed.json` with the reason.
//! 4. It copies the output into the log and waits for the end.
//! 5. It writes `ended.json`, which says how the container ended, waits
//!    until the rest of the output is in the log, though not for ever, writes
//!    `exit.json` and ends, which frees the lock.
//!
//! `start`, `kill`, `delete` and the rest are not its business: whoever
//! wants them calls the OCI runtime.
//!
//! # Why a sub-reaper
//!
//! After `create` the OCI runtime is gone and its child, the container, is
//! an orphan. The kernel gives it to the nearest ancestor that is a
//! sub-reaper (prctl(2), `PR_SET_CHILD_SUBREAPER`), so the monitor becomes
//! its parent and can wait for it. The alternative is the OCI runtime in
//! the foreground (`run`), with the monitor as its parent. That keeps a
//! second process per container, joins the operations `create` and `start`
//! of the specification into one, and shows a signal only as the exit code
//! 128 + n, which a program can also return itself. `nix` has a safe call
//! for the sub-reaper, so there is no reason for the alternative.
//!
//! # What is left when something ends early
//!
//! The lock is held as long as the monitor lives, and the kernel frees it
//! however the monitor ends. Every file is written next to its place and
//! moved there, so each is there completely or not at all. If the lock is
//! free and there is no `exit.json`, nobody saw how the container ended.

use crate::cgroup::CgroupPaths;
use crate::models::LogConfig;
use crate::pod_sandbox;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// The argument that makes a program the monitor of a container.
pub const COMMAND: &str = "container-monitor";

/// The argument that makes a program wait for one command in a container
/// that runs already. It ends the way the command does.
///
/// The OCI runtime could do that itself: in the foreground it copies the
/// output and returns the exit code. But it goes on as long as anybody
/// holds the output open, and that can be a process the command left
/// behind. So it only starts the command (`exec --detach`), with the output
/// connected directly, and this process waits for the first process of it.
pub const EXEC: &str = "container-exec";

/// The names in the folder of a container.
pub mod files {
    /// [`super::MonitorConfig`], written before the monitor starts.
    pub const CONFIG: &str = "monitor.json";
    /// Locked as long as the monitor lives.
    pub const LOCK: &str = "monitor.lock";
    /// The bundle for the OCI runtime: `config.json`.
    pub const BUNDLE: &str = "bundle";
    /// [`super::Created`]: the container is there and waits for `start`.
    pub const CREATED: &str = "created.json";
    /// [`super::Failed`]: there will be no container.
    pub const FAILED: &str = "failed.json";
    /// [`super::Started`], written by whoever starts the container.
    pub const STARTED: &str = "started.json";
    /// [`super::ExitRecord`]: the container has ended, and its output may
    /// still be on its way to the log. For whoever does not want to wait
    /// for that.
    pub const ENDED: &str = "ended.json";
    /// [`super::ExitRecord`]: the container has ended, and everything is
    /// written down.
    pub const EXIT: &str = "exit.json";
    /// What the monitor itself has to say.
    pub const MESSAGES: &str = "monitor.log";

    // In the folder of a command for a running container:

    /// [`super::ExecConfig`].
    pub const EXEC: &str = "exec.json";
    /// The process for the OCI runtime (`process` in config.md).
    pub const PROCESS: &str = "process.json";
    /// The number of the first process of the command.
    pub const PID: &str = "pid";
}

/// What is needed to run a command in a container.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecConfig {
    /// The id of the container for the OCI runtime.
    pub id: String,
    pub runtime: PathBuf,
    pub runtime_root: PathBuf,
}

/// What a monitor needs to know.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonitorConfig {
    /// The id of the container for the OCI runtime.
    pub id: String,
    /// The OCI runtime, an absolute path.
    pub runtime: PathBuf,
    /// Where the OCI runtime keeps its state (`--root`).
    pub runtime_root: PathBuf,
    pub log_path: PathBuf,
    pub log: LogConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Created {
    /// The first process of the container, as this computer sees it.
    pub pid: u32,
    pub cgroups: CgroupPaths,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Failed {
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Started {
    /// When the OCI runtime was told to start the container.
    pub at: DateTime<Utc>,
}

/// How a container ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExitRecord {
    /// What the first process of the container returned; `None` if a signal
    /// ended it.
    pub exit_code: Option<i32>,
    /// The signal that ended it.
    pub signal: Option<i32>,
    /// `None` if it ended before it was started.
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: DateTime<Utc>,
    /// Whether the kernel ended the container because it reached its
    /// memory limit or the computer had no memory left.
    pub oom_killed: bool,
    /// How many processes of the container the kernel ended for that
    /// reason. The container can survive the end of some.
    #[serde(default)]
    pub oom_kills: u64,
    /// Output that could not be written to the log.
    #[serde(default)]
    pub lost_log_bytes: u64,
}

impl ExitRecord {
    /// The one number Kubernetes shows: the exit code, or 128 and the
    /// number of the signal.
    pub fn code(&self) -> i32 {
        match (self.exit_code, self.signal) {
            (Some(code), _) => code,
            (None, Some(signal)) => 128 + signal,
            (None, None) => 255,
        }
    }
}

/// Be the monitor of a container, or wait for a command in one, if that is
/// what this program was started for (`<program> container-monitor <folder>`
/// or `<program> container-exec <folder>`), and do not return then. The two
/// processes for a [`pod_sandbox`] begin here as well.
///
/// This has to be the first thing in `main`, before anything reads the
/// arguments. It can be called from within an async runtime.
pub fn run_if_requested() {
    let mut args = std::env::args_os().skip(1);
    let work: fn(&Path) -> Result<i32, String> = match args.next().as_deref() {
        Some(name) if name == COMMAND => monitor,
        Some(name) if name == EXEC => run_command,
        Some(name) if name == pod_sandbox::NAMESPACES => pod_sandbox::make_namespaces,
        Some(name) if name == pod_sandbox::INIT => pod_sandbox::init,
        _ => return,
    };
    let folder = args.next().map(PathBuf::from);
    let result = match (folder, args.next()) {
        // On a thread of its own, where no async runtime is entered yet.
        (Some(folder), None) if folder.is_absolute() => std::thread::spawn(move || work(&folder))
            .join()
            .unwrap_or_else(|_| Err("this program has a fault".into())),
        _ => Err("expected the folder of a container or a command".into()),
    };
    std::process::exit(result.unwrap_or_else(|why| {
        eprintln!("cave-cri: {why}");
        1
    }));
}

#[cfg(not(target_os = "linux"))]
fn monitor(_folder: &Path) -> Result<i32, String> {
    Err("containers need Linux".into())
}

#[cfg(not(target_os = "linux"))]
fn run_command(_folder: &Path) -> Result<i32, String> {
    Err("containers need Linux".into())
}

#[cfg(target_os = "linux")]
use on_linux::{monitor, run_command};

/// Write `value` to `path` so that the file is there completely or not at
/// all.
pub(crate) fn write_json<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    let new = path.with_extension("new");
    std::fs::write(&new, serde_json::to_vec(value)?)?;
    std::fs::rename(&new, path)
}

/// [`write_json`] for something that has to be there after the computer ended
/// suddenly: without this the file could have its name and no content.
pub(crate) fn write_json_synced<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    let new = path.with_extension("new");
    std::fs::write(&new, serde_json::to_vec(value)?)?;
    std::fs::File::open(&new)?.sync_all()?;
    std::fs::rename(&new, path)
}

/// Read what [`write_json`] wrote; `None` if there is no such file.
pub(crate) fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> std::io::Result<Option<T>> {
    let content = match std::fs::read(path) {
        Ok(content) => content,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    serde_json::from_slice(&content).map(Some).map_err(|e| {
        let why = format!("{}: {e}", path.display());
        std::io::Error::new(std::io::ErrorKind::InvalidData, why)
    })
}

#[cfg(target_os = "linux")]
mod on_linux {
    use super::*;
    use crate::log_v2::{LogWriter, Stream};
    use nix::fcntl::{Flock, FlockArg, OFlag};
    use rustix::process::{wait, WaitOptions, WaitStatus};
    use std::fs::File;
    use std::io::{Read, Write};
    use std::os::fd::OwnedFd;
    use std::process::Stdio;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    /// The record is written over this much that is there from the start.
    const RECORD_BYTES: usize = 4096;
    /// How long the output may be silent after the end of the container
    /// before it is given up.
    const SILENCE: Duration = Duration::from_secs(2);
    const MAX_SILENCES: u32 = 30;

    /// Have the OCI runtime run a command, with the output of this process as
    /// its output, and return how it ended: its exit code, or 128 and the
    /// number of the signal.
    pub(super) fn run_command(folder: &Path) -> Result<i32, String> {
        let result = start_command(folder).and_then(|pid| end_of(pid, "the command"));
        match result {
            Ok(status) => Ok(status
                .exit_status()
                .unwrap_or(128 + status.terminating_signal().unwrap_or(127))),
            Err(message) => {
                let failed = Failed {
                    message: message.clone(),
                };
                write_json(&folder.join(files::FAILED), &failed).map_err(|e| e.to_string())?;
                Err(message)
            }
        }
    }

    fn start_command(folder: &Path) -> Result<u32, String> {
        let config: ExecConfig = read_json(&folder.join(files::EXEC))
            .map_err(|e| format!("{}: {e}", files::EXEC))?
            .ok_or_else(|| format!("{} is missing", files::EXEC))?;
        nix::sys::prctl::set_child_subreaper(true).map_err(|e| format!("sub-reaper: {e}"))?;
        let mut call = crate::oci_runtime::command(&config.runtime, &config.runtime_root);
        let pid_file = folder.join(files::PID);
        let log = folder.join("exec.log");
        call.arg("--log")
            .arg(&log)
            .args(["--log-format", "json", "exec", "--detach", "--process"])
            .arg(folder.join(files::PROCESS))
            .arg("--pid-file")
            .arg(&pid_file)
            .arg(&config.id)
            .stdin(Stdio::null());
        started(call, &config.runtime, &log, &pid_file)
    }

    /// Call the OCI runtime to start something, and return its first process.
    fn started(
        mut call: std::process::Command,
        runtime: &Path,
        log: &Path,
        pid_file: &Path,
    ) -> Result<u32, String> {
        let runtime = runtime.display();
        let ended = call
            .status()
            .map_err(|e| format!("{runtime} cannot be started: {e}"))?;
        if !ended.success() {
            let log = std::fs::read_to_string(log).unwrap_or_default();
            return Err(crate::oci_runtime::last_error(&log)
                .unwrap_or_else(|| format!("{runtime} ended with {ended}")));
        }
        std::fs::read_to_string(pid_file)
            .ok()
            .and_then(|pid| pid.trim().parse().ok())
            .ok_or_else(|| format!("{runtime} named no process"))
    }

    /// Wait for the end of the process `pid`, a child of this one.
    fn end_of(pid: u32, what: &str) -> Result<WaitStatus, String> {
        loop {
            match wait(WaitOptions::empty()) {
                Ok(Some((child, status))) if child.as_raw_nonzero().get() == pid as i32 => {
                    return Ok(status);
                }
                // Something else that lost its parent.
                Ok(_) => {}
                Err(rustix::io::Errno::INTR) => {}
                Err(e) => return Err(format!("{what} cannot be waited for: {e}")),
            }
        }
    }

    pub(super) fn monitor(folder: &Path) -> Result<i32, String> {
        // Fails for the leader of a process group, who is not tied to a
        // terminal by its parent either.
        nix::unistd::setsid().ok();
        std::env::set_current_dir("/").map_err(|e| e.to_string())?;
        let _handlers = outlive_signals().map_err(|e| format!("signals: {e}"))?;

        let lock = File::create(folder.join(files::LOCK)).map_err(|e| e.to_string())?;
        // Close-on-exec, as everything std opens: no child holds it.
        let _lock = Flock::lock(lock, FlockArg::LockExclusiveNonblock)
            .map_err(|(_, e)| format!("the container has a monitor already: {e}"))?;

        let watched = begin(folder).and_then(|container| {
            write_json(&folder.join(files::CREATED), &container.created)
                .map_err(|e| format!("{}: {e}", files::CREATED))?;
            Ok(container)
        });
        match watched {
            Ok(container) => container.watch(folder).map(|()| 0),
            Err(message) => {
                let failed = Failed {
                    message: message.clone(),
                };
                write_json(&folder.join(files::FAILED), &failed).map_err(|e| e.to_string())?;
                Err(message)
            }
        }
    }

    /// Take the signals that would end this process and leave it at that:
    /// what stops cave-runtime, be it a terminal, a service manager or the
    /// computer going down, stops containers in its own way, and a monitor
    /// ends when its container has.
    ///
    /// They are handled and not ignored or blocked. A child would inherit
    /// that, the container with it, and could not be asked to stop.
    fn outlive_signals() -> std::io::Result<tokio::runtime::Runtime> {
        use tokio::signal::unix::{signal, SignalKind};
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let inside = runtime.enter();
        for kind in [
            SignalKind::terminate(),
            SignalKind::interrupt(),
            SignalKind::hangup(),
            SignalKind::quit(),
            SignalKind::user_defined1(),
            SignalKind::user_defined2(),
            SignalKind::alarm(),
        ] {
            // The handler stays when the stream it feeds is gone.
            drop(signal(kind)?);
        }
        drop(inside);
        Ok(runtime)
    }

    /// A container that has been created, and what is known of it.
    struct Container {
        created: Created,
        oom_kills_before: u64,
        output: Output,
    }

    /// Everything up to the created container.
    fn begin(folder: &Path) -> Result<Container, String> {
        let at = |name: &str, e: std::io::Error| format!("{name}: {e}");
        let config: MonitorConfig = read_json(&folder.join(files::CONFIG))
            .map_err(|e| at(files::CONFIG, e))?
            .ok_or_else(|| format!("{} is missing", files::CONFIG))?;
        reserve_record(folder).map_err(|e| at(files::EXIT, e))?;
        nix::sys::prctl::set_child_subreaper(true).map_err(|e| format!("sub-reaper: {e}"))?;
        // The kernel should look elsewhere first when memory runs out. Only
        // root may ask for it, and the container has a value of its own.
        std::fs::write("/proc/self/oom_score_adj", "-999").ok();

        let log = LogWriter::open(&config.log_path, &config.log).map_err(|e| e.to_string())?;
        let (output, stdout, stderr) =
            Output::to(Arc::new(Mutex::new(log))).map_err(|e| format!("output: {e}"))?;
        let pid = create(&config, folder, stdout, stderr)?;

        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
        let parent = stat
            .rsplit(')')
            .next()
            .and_then(|rest| rest.split_whitespace().nth(1))
            .and_then(|parent| parent.parse().ok());
        if parent != Some(std::process::id()) {
            return Err(format!(
                "{} did not leave the container to its monitor",
                config.runtime.display()
            ));
        }
        let cgroups = CgroupPaths::of_process(pid).map_err(|e| format!("cgroups: {e}"))?;
        Ok(Container {
            oom_kills_before: cgroups.oom_kills().unwrap_or(0),
            created: Created { pid, cgroups },
            output,
        })
    }

    /// Have the OCI runtime create the container. Returns its first process.
    fn create(
        config: &MonitorConfig,
        folder: &Path,
        stdout: OwnedFd,
        stderr: OwnedFd,
    ) -> Result<u32, String> {
        let log = folder.join("create.log");
        let pid_file = folder.join(files::PID);
        let mut call = crate::oci_runtime::command(&config.runtime, &config.runtime_root);
        // The container inherits the output. Errors of the runtime are kept
        // apart from it in a file.
        call.arg("--log")
            .arg(&log)
            .args(["--log-format", "json", "create", "--bundle"])
            .arg(folder.join(files::BUNDLE))
            .arg("--pid-file")
            .arg(&pid_file)
            .arg(&config.id)
            .stdin(Stdio::null())
            .stdout(stdout)
            .stderr(stderr);
        // The call is dropped in there, and with it this side of the pipes.
        started(call, &config.runtime, &log, &pid_file)
    }

    impl Container {
        /// Wait for the end and write it down.
        fn watch(self, folder: &Path) -> Result<(), String> {
            let status = end_of(self.created.pid, "the container")?;
            let finished_at = Utc::now();
            // The cgroup is there until the container is deleted.
            let oom_kills = self
                .created
                .cgroups
                .oom_kills()
                .unwrap_or(0)
                .saturating_sub(self.oom_kills_before);
            let (exit_code, signal) = (status.exit_status(), status.terminating_signal());
            let killed = signal == Some(9) || exit_code == Some(128 + 9);
            let started: Option<Started> = read_json(&folder.join(files::STARTED)).ok().flatten();
            let mut record = ExitRecord {
                exit_code,
                signal,
                started_at: started.map(|started| started.at),
                finished_at,
                oom_killed: killed && oom_kills > 0,
                oom_kills,
                lost_log_bytes: 0,
            };
            // Without this one everybody just has to wait for the next.
            write_json(&folder.join(files::ENDED), &record).ok();
            record.lost_log_bytes = self.output.finish();
            // This is what the monitor is for, so it is not given up easily.
            for attempt in 0.. {
                match write_record(folder, &record) {
                    Ok(()) => break,
                    Err(e) if attempt == 60 => return Err(format!("{}: {e}", files::EXIT)),
                    Err(e) => {
                        eprintln!("{COMMAND}: {}: {e}, trying again", files::EXIT);
                        std::thread::sleep(Duration::from_secs(1));
                    }
                }
            }
            Ok(())
        }
    }

    fn reserved_record(folder: &Path) -> PathBuf {
        folder.join(files::EXIT).with_extension("new")
    }

    /// Take the room for the record while there is some.
    fn reserve_record(folder: &Path) -> std::io::Result<()> {
        let mut file = File::create(reserved_record(folder))?;
        file.write_all(&[b' '; RECORD_BYTES])?;
        file.sync_all()
    }

    /// Write the record over the reserved room. The spaces that remain
    /// behind it are no part of a JSON value.
    fn write_record(folder: &Path, record: &ExitRecord) -> std::io::Result<()> {
        let mut content = serde_json::to_vec(record)?;
        if content.len() < RECORD_BYTES {
            content.resize(RECORD_BYTES, b' ');
        }
        let new = reserved_record(folder);
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&new)?;
        file.write_all(&content)?;
        file.sync_data()?;
        std::fs::rename(new, folder.join(files::EXIT))
    }

    /// The output of the container on its way into the log.
    struct Output {
        progress: Arc<Progress>,
        ended: Receiver<()>,
        copies: u32,
    }

    /// How far the output is, in bytes. This can be read while somebody has
    /// the log and does not get on with it.
    #[derive(Default)]
    struct Progress {
        /// What is in the log or lost.
        done: AtomicU64,
        /// What is being written now.
        writing: AtomicU64,
        /// What could not be written.
        lost: AtomicU64,
    }

    impl Output {
        /// Two pipes whose content goes into `log`. Returns the ends for
        /// standard output and standard error of the container.
        fn to(log: Arc<Mutex<LogWriter>>) -> std::io::Result<(Self, OwnedFd, OwnedFd)> {
            let progress = Arc::new(Progress::default());
            let (sender, ended) = std::sync::mpsc::channel();
            let pipe = |stream: Stream, sender: Sender<()>| -> std::io::Result<OwnedFd> {
                let (read, write) = nix::unistd::pipe2(OFlag::O_CLOEXEC)?;
                let (log, progress) = (log.clone(), progress.clone());
                std::thread::Builder::new()
                    .name(stream.as_str().into())
                    .spawn(move || {
                        copy(File::from(read), stream, &log, &progress);
                        sender.send(()).ok();
                    })?;
                Ok(write)
            };
            let stdout = pipe(Stream::Stdout, sender.clone())?;
            let stderr = pipe(Stream::Stderr, sender)?;
            let output = Self {
                progress,
                ended,
                copies: 2,
            };
            Ok((output, stdout, stderr))
        }

        /// Wait until all output is in the log. A process that is left
        /// behind can keep a pipe open for ever: if nothing moves any more,
        /// that is the end too. Returns how many bytes were lost.
        fn finish(self) -> u64 {
            self.finish_after(SILENCE, MAX_SILENCES)
        }

        /// [`Output::finish`], which looks every `silence` whether something
        /// moves, and `max` times at the most: the disk of the log can stand
        /// still. What is on its way then is lost.
        fn finish_after(self, silence: Duration, max: u32) -> u64 {
            let now = |bytes: &AtomicU64| bytes.load(Ordering::SeqCst);
            let mut left = self.copies;
            let mut silences = 0;
            let mut before = now(&self.progress.done);
            while left > 0 {
                match self.ended.recv_timeout(silence) {
                    Ok(()) => left -= 1,
                    Err(RecvTimeoutError::Disconnected) => break,
                    Err(RecvTimeoutError::Timeout) => {
                        silences += 1;
                        let done = now(&self.progress.done);
                        let writing = now(&self.progress.writing) > 0;
                        if (done == before && !writing) || silences == max {
                            break;
                        }
                        before = done;
                    }
                }
            }
            now(&self.progress.lost) + now(&self.progress.writing)
        }
    }

    /// Copy the output of one stream until its end. The buffer is all the
    /// memory this takes: a container that writes faster than the disk
    /// waits for the disk.
    fn copy(mut from: File, stream: Stream, log: &Mutex<LogWriter>, progress: &Progress) {
        let write = |work: &dyn Fn(&mut LogWriter)| {
            let mut log = log.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            work(&mut log);
            // The other stream has the same log and must not be quicker.
            progress.lost.store(log.lost_bytes(), Ordering::SeqCst);
        };
        let mut buffer = vec![0u8; 32 * 1024];
        loop {
            match from.read(&mut buffer) {
                Ok(0) => break,
                Ok(n) => {
                    let bytes = n as u64;
                    progress.writing.fetch_add(bytes, Ordering::SeqCst);
                    write(&|log| log.write(stream, &buffer[..n]));
                    progress.done.fetch_add(bytes, Ordering::SeqCst);
                    progress.writing.fetch_sub(bytes, Ordering::SeqCst);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        write(&|log| log.finish(stream));
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// A disk can stand still, and whoever writes to it with it. The end
        /// of the container is written down without the last output.
        #[test]
        fn a_log_that_stands_still_is_not_waited_for() {
            let dir = tempfile::tempdir().unwrap();
            let log = LogWriter::open(&dir.path().join("c.log"), &LogConfig::default());
            let log = Arc::new(Mutex::new(log.unwrap()));
            let (output, stdout, stderr) = Output::to(log.clone()).unwrap();
            // Whoever wants to write waits from here on.
            let still = log.lock().unwrap();
            File::from(stdout).write_all(b"on its way\n").unwrap();
            drop(stderr);
            while output.progress.writing.load(Ordering::SeqCst) == 0 {
                std::thread::sleep(Duration::from_millis(1));
            }
            let (sender, finished) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let lost = output.finish_after(Duration::from_millis(20), 3);
                sender.send(lost).ok();
            });
            let lost = finished.recv_timeout(Duration::from_secs(30));
            assert_eq!(lost, Ok(11));
            drop(still);
        }
    }
}
