// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The monitor of a container: a process that stays with it, keeps its
//! output and writes down how it ended.
//!
//! The OCI runtime is a script that stands in for one
//! (`common/stand-in-runtime.sh`), so all of this runs without root. What
//! the monitor does with a real one is in `containers.rs`.

#![cfg(target_os = "linux")]

#[path = "common/needs.rs"]
#[allow(dead_code)]
mod needs;

use cave_cri::log_v2::{read_logs, stitch_partials, LogOptions, Stream};
use cave_cri::models::LogConfig;
use cave_cri::monitor::{files, Created, ExitRecord, Failed, MonitorConfig, Started, COMMAND};
use nix::sys::signal::{kill, Signal};
use nix::unistd::Pid;
use serde::de::DeserializeOwned;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const MONITOR: &str = env!("CARGO_BIN_EXE_cave-cri-monitor");

/// One container: its folder, and the monitor once it runs.
struct Scene {
    dir: tempfile::TempDir,
    container: PathBuf,
    log: PathBuf,
    monitor: Option<Child>,
}

impl Scene {
    fn new(command: &str) -> Self {
        Self::with_log(command, LogConfig::default())
    }

    fn with_log(command: &str, log: LogConfig) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let container = dir.path().join("container");
        Self::at(dir, container, command, log)
    }

    fn at(dir: tempfile::TempDir, container: PathBuf, command: &str, log: LogConfig) -> Self {
        std::fs::create_dir_all(container.join(files::BUNDLE)).unwrap();
        std::fs::write(container.join(files::BUNDLE).join("command"), command).unwrap();
        let runtime = dir.path().join("runtime.sh");
        // Another process writes it: a program cannot be started as long as
        // somebody has it open for writing, and that would be every process
        // that another test starts at the same moment.
        let written = Command::new("/bin/sh")
            .args(["-c", "printf '%s\\n' \"$1\" >\"$0\" && chmod 755 \"$0\""])
            .arg(&runtime)
            .arg(include_str!("common/stand-in-runtime.sh"))
            .status();
        assert!(written.unwrap().success());
        let log_path = dir.path().join("logs/out.log");
        std::fs::create_dir(log_path.parent().unwrap()).unwrap();
        let config = MonitorConfig {
            id: "0f0e0d0c-0000-4000-8000-000000000001".into(),
            runtime,
            runtime_root: dir.path().join("runtime"),
            log_path: log_path.clone(),
            log,
        };
        let config = serde_json::to_vec(&config).unwrap();
        std::fs::write(container.join(files::CONFIG), config).unwrap();
        Self {
            dir,
            container,
            log: log_path,
            monitor: None,
        }
    }

    fn command(&self) -> Command {
        let mut command = Command::new(MONITOR);
        command
            .arg(COMMAND)
            .arg(&self.container)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        command
    }

    /// Start the monitor and wait until the container is created.
    fn create(&mut self) -> Created {
        self.monitor = Some(self.command().spawn().unwrap());
        self.wait_for(files::CREATED)
    }

    /// Let the container begin, as `start` does.
    fn start(&self) {
        let started = Started {
            at: chrono::Utc::now(),
        };
        let started = serde_json::to_vec(&started).unwrap();
        std::fs::write(self.container.join(files::STARTED), started).unwrap();
        std::fs::write(self.container.join(files::BUNDLE).join("go"), b"").unwrap();
    }

    fn has(&self, name: &str) -> bool {
        self.container.join(name).exists()
    }

    /// The content of the file `name` as soon as it is there. Whenever it
    /// is there it is complete.
    fn wait_for<T: DeserializeOwned>(&self, name: &str) -> T {
        let path = self.container.join(name);
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            if let Ok(content) = std::fs::read(&path) {
                return serde_json::from_slice(&content).unwrap_or_else(|e| {
                    panic!("{name}: {e}: {:?}", String::from_utf8_lossy(&content))
                });
            }
            assert!(
                Instant::now() < deadline,
                "{name} did not appear; there is {:?}",
                std::fs::read_dir(&self.container)
                    .unwrap()
                    .map(|e| e.unwrap().file_name())
                    .collect::<Vec<_>>()
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Run the container to its end. The monitor has to end with it.
    fn run(&mut self) -> ExitRecord {
        self.create();
        self.start();
        self.end()
    }

    fn end(&mut self) -> ExitRecord {
        let record = self.wait_for(files::EXIT);
        if let Some(mut monitor) = self.monitor.take() {
            assert!(monitor.wait().unwrap().success());
        }
        record
    }

    /// The whole lines of one stream.
    fn lines(&self, stream: Stream) -> Vec<String> {
        let entries = read_logs(&self.log, &LogOptions::default()).unwrap();
        let entries = entries.into_iter().filter(|e| e.stream == stream).collect();
        let lines = stitch_partials(entries).into_iter();
        lines.map(|e| e.message).collect()
    }
}

impl Drop for Scene {
    fn drop(&mut self) {
        // Whatever a test that failed left behind.
        if let Ok(created) = std::fs::read(self.container.join(files::CREATED)) {
            if !self.has(files::EXIT) {
                let created: Created = serde_json::from_slice(&created).unwrap();
                kill(Pid::from_raw(created.pid as i32), Signal::SIGKILL).ok();
            }
        }
        if let Some(monitor) = &mut self.monitor {
            monitor.kill().ok();
            monitor.wait().ok();
        }
    }
}

#[test]
fn the_exit_code_is_written_down() {
    let mut scene = Scene::new("exit 7");
    let before = chrono::Utc::now();
    let created = scene.create();
    assert!(Path::new(&format!("/proc/{}", created.pid)).exists());
    assert!(!scene.has(files::EXIT));
    let id = std::fs::read_to_string(scene.container.join(files::BUNDLE).join("id")).unwrap();
    assert_eq!(id.trim(), "0f0e0d0c-0000-4000-8000-000000000001");
    scene.start();

    let record = scene.end();

    assert_eq!((record.exit_code, record.signal), (Some(7), None));
    assert_eq!(record.code(), 7);
    let started = record.started_at.unwrap();
    assert!(before <= started && started <= record.finished_at);
    assert!(record.finished_at <= chrono::Utc::now());
    assert!(!record.oom_killed);
    assert!(!scene.has(files::FAILED));
}

/// A signal is not an exit code, and neither is one that only the C library
/// has a name for: systemd ends a container with `SIGRTMIN+3`.
#[test]
fn the_signal_is_written_down() {
    for signal in [9, 15, 37] {
        let mut scene = Scene::new(&format!("kill -{signal} $$; sleep 10"));
        let record = scene.run();
        assert_eq!((record.exit_code, record.signal), (None, Some(signal)));
        assert_eq!(record.code(), 128 + signal, "as Kubernetes shows it");
    }
}

#[test]
fn output_goes_into_the_log_of_its_stream() {
    let mut scene = Scene::new(
        "echo one; echo bad >&2; printf 'no end'; printf '\\377\\n' >&2; sleep 0.1; printf ' yet'",
    );
    scene.run();
    assert_eq!(scene.lines(Stream::Stdout), ["one", "no end yet"]);
    assert_eq!(scene.lines(Stream::Stderr), ["bad", "\u{fffd}"]);
}

/// The container gets nothing of the monitor but its output: no open files,
/// no signals that are held back, and an environment of its own.
#[test]
fn a_container_inherits_nothing_from_its_monitor() {
    // The shell reads its own state: while it starts a program it holds all
    // signals back, and that program could see it.
    let mut scene = Scene::new(
        "ls /proc/$$/fd; echo; \
         while read -r line; do case $line in SigIgn*|SigBlk*) echo \"$line\";; esac; done \
         < /proc/$$/status; echo; cat /proc/$$/environ",
    );
    // Something nobody should see.
    let monitor = scene.command().env("SECRET_OF_THE_SERVER", "x").spawn();
    scene.monitor = Some(monitor.unwrap());
    scene.wait_for::<Created>(files::CREATED);
    scene.start();
    scene.end();
    let lines = scene.lines(Stream::Stdout);
    let mut parts = lines.split(|line| line.is_empty());
    let files: Vec<&str> = parts.next().unwrap().iter().map(String::as_str).collect();
    // 10 and above are how a shell reads its script.
    let files: Vec<&&str> = files.iter().filter(|fd| fd.len() == 1).collect();
    assert_eq!(files, [&"0", &"1", &"2"]);
    for mask in parts.next().unwrap() {
        let (name, bits) = mask.split_once(':').unwrap();
        let bits = u64::from_str_radix(bits.trim(), 16).unwrap();
        // The script that stands in for the runtime puts the container into
        // the background, where a shell ignores SIGINT and SIGQUIT.
        assert_eq!(bits & !0b110, 0, "{name}: {bits:x}");
    }
    assert!(!parts
        .flatten()
        .any(|line| line.contains("SECRET_OF_THE_SERVER")));
}

/// What stops cave-runtime does not stop the monitors. Only the end of its
/// container ends a monitor.
#[test]
fn signals_do_not_end_a_monitor() {
    let mut scene = Scene::new("read line < \"$(dirname \"$0\")/end\"; exit 5");
    let end = scene.container.join(files::BUNDLE).join("end");
    nix::unistd::mkfifo(&end, nix::sys::stat::Mode::S_IRWXU).unwrap();
    scene.create();
    scene.start();
    let monitor = Pid::from_raw(scene.monitor.as_ref().unwrap().id() as i32);
    for signal in [
        Signal::SIGTERM,
        Signal::SIGINT,
        Signal::SIGHUP,
        Signal::SIGQUIT,
    ] {
        kill(monitor, signal).unwrap();
    }
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(scene.monitor.as_mut().unwrap().try_wait().unwrap(), None);

    std::fs::write(&end, "now\n").unwrap();

    assert_eq!(scene.end().exit_code, Some(5));
}

/// The monitor is in a session of its own and does not need its parent.
#[test]
fn a_monitor_outlives_the_process_that_started_it() {
    let mut scene = Scene::new("echo still here; exit 3");
    let started = Command::new("/bin/sh")
        .args([
            "-c",
            "\"$0\" \"$@\" >/dev/null 2>&1 & echo $!",
            MONITOR,
            COMMAND,
        ])
        .arg(&scene.container)
        .output()
        .unwrap();
    let monitor: i32 = String::from_utf8(started.stdout)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    scene.wait_for::<Created>(files::CREATED);
    // The shell is gone. Field 4 of stat is the parent, 6 the session.
    let stat = std::fs::read_to_string(format!("/proc/{monitor}/stat")).unwrap();
    let fields: Vec<&str> = stat
        .rsplit(')')
        .next()
        .unwrap()
        .split_whitespace()
        .collect();
    assert_eq!(fields[3], monitor.to_string(), "its own session");
    scene.start();

    let record = scene.end();

    assert_eq!(record.exit_code, Some(3));
    assert_eq!(scene.lines(Stream::Stdout), ["still here"]);
}

#[test]
fn a_container_that_cannot_be_created_says_why() {
    let mut scene = Scene::new("exit 0");
    std::fs::write(
        scene.container.join(files::BUNDLE).join("refuse"),
        "exec: \\\"nope\\\": executable file not found",
    )
    .unwrap();
    scene.monitor = Some(scene.command().spawn().unwrap());
    let failed: Failed = scene.wait_for(files::FAILED);
    assert_eq!(failed.message, "exec: \"nope\": executable file not found");
    assert!(!scene.monitor.take().unwrap().wait().unwrap().success());
    assert!(!scene.has(files::CREATED) && !scene.has(files::EXIT));

    // A runtime that says nothing.
    let mut scene = Scene::new("exit 0");
    std::fs::write(scene.container.join(files::BUNDLE).join("silent"), "").unwrap();
    scene.monitor = Some(scene.command().spawn().unwrap());
    let failed: Failed = scene.wait_for(files::FAILED);
    assert!(failed.message.contains("exit status: 3"), "{failed:?}");

    // One that is ended in the middle.
    let mut scene = Scene::new("exit 0");
    std::fs::write(scene.container.join(files::BUNDLE).join("killed"), "").unwrap();
    scene.monitor = Some(scene.command().spawn().unwrap());
    let failed: Failed = scene.wait_for(files::FAILED);
    assert!(failed.message.contains("signal: 9"), "{failed:?}");

    // No runtime.
    let mut scene = Scene::new("exit 0");
    std::fs::remove_file(scene.dir.path().join("runtime.sh")).unwrap();
    scene.monitor = Some(scene.command().spawn().unwrap());
    let failed: Failed = scene.wait_for(files::FAILED);
    assert!(failed.message.contains("runtime.sh"), "{failed:?}");

    // No log.
    let mut scene = Scene::new("exit 0");
    std::fs::remove_dir(scene.dir.path().join("logs")).unwrap();
    scene.monitor = Some(scene.command().spawn().unwrap());
    let failed: Failed = scene.wait_for(files::FAILED);
    assert!(failed.message.contains("out.log"), "{failed:?}");
}

/// Two monitors would each wait for a container that is there once.
#[test]
fn a_container_has_one_monitor() {
    let mut scene = Scene::new("exit 0");
    scene.create();
    let second = scene.command().status().unwrap();
    assert!(!second.success());
    assert!(!scene.has(files::FAILED), "the first one is not disturbed");
    scene.start();
    assert_eq!(scene.end().exit_code, Some(0));
}

/// 200 MB without a line end, as fast as they come.
#[test]
fn a_container_that_writes_without_a_pause_fills_nothing() {
    let limits = LogConfig {
        max_size_bytes: 1024 * 1024,
        max_files: 3,
    };
    let mut scene = Scene::with_log(
        "head -c 200000000 /dev/zero | tr '\\0' x; echo; echo the end",
        limits,
    );
    scene.create();
    let status = format!("/proc/{}/status", scene.monitor.as_ref().unwrap().id());
    scene.start();
    let mut peak_kb = 0;
    while !scene.has(files::EXIT) {
        let status = std::fs::read_to_string(&status).unwrap_or_default();
        let line = status.lines().find_map(|l| l.strip_prefix("VmHWM:"));
        if let Some(kb) = line.and_then(|l| l.split_whitespace().next()) {
            peak_kb = kb.parse().unwrap();
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let record = scene.end();

    assert_eq!((record.exit_code, record.lost_log_bytes), (Some(0), 0));
    assert!(
        peak_kb > 0 && peak_kb < 64 * 1024,
        "the monitor took {peak_kb} kB"
    );
    let files: Vec<u64> = std::fs::read_dir(scene.log.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().metadata().unwrap().len())
        .collect();
    assert_eq!(files.len(), 3);
    assert!(files.iter().sum::<u64>() <= 3 * 1024 * 1024, "{files:?}");
    assert_eq!(scene.lines(Stream::Stdout).last().unwrap(), "the end");
}

/// The container goes on and ends the way it would, and the record says
/// that something is missing.
#[test]
fn a_log_that_cannot_be_written_does_not_hold_a_container_up() {
    let limits = LogConfig {
        max_size_bytes: 100_000,
        max_files: 2,
    };
    let mut scene = Scene::with_log("head -c 5000000 /dev/zero | tr '\\0' x; exit 4", limits);
    scene.create();
    std::fs::remove_dir_all(scene.log.parent().unwrap()).unwrap();
    scene.start();
    let record = scene.end();
    assert_eq!(record.exit_code, Some(4));
    assert_eq!(record.lost_log_bytes, 5_000_000);
}

/// A process that the container left behind can keep the output open. How
/// the container ended is written down all the same.
#[test]
fn a_process_that_stays_behind_is_not_waited_for() {
    let mut scene = Scene::new("sleep 60 & echo $! ; exit 6");
    let begin = Instant::now();
    let record = scene.run();
    assert_eq!(record.exit_code, Some(6));
    assert!(begin.elapsed() < Duration::from_secs(30));
    let left: i32 = scene.lines(Stream::Stdout)[0].parse().unwrap();
    kill(Pid::from_raw(left), Signal::SIGKILL).unwrap();
}

/// How a container ended is known before its output is complete.
#[test]
fn the_end_is_known_before_the_output_is_complete() {
    let mut scene = Scene::new("sleep 60 & echo $! ; exit 6");
    scene.create();
    scene.start();
    let first: ExitRecord = scene.wait_for(files::ENDED);
    // Somebody may still write something.
    assert!(!scene.has(files::EXIT));
    let record = scene.end();
    assert_eq!(first, record);
    assert_eq!((record.exit_code, record.lost_log_bytes), (Some(6), 0));
    let left: i32 = scene.lines(Stream::Stdout)[0].parse().unwrap();
    kill(Pid::from_raw(left), Signal::SIGKILL).unwrap();
}

/// The record has its place on the disk from the beginning, so it can be
/// written when nothing else can.
#[test]
fn the_end_is_written_down_on_a_full_disk() {
    if !needs::root("the_end_is_written_down_on_a_full_disk") {
        return;
    }
    use nix::mount::{mount, umount2, MntFlags, MsFlags};
    struct Mounted(PathBuf);
    impl Drop for Mounted {
        fn drop(&mut self) {
            umount2(&self.0, MntFlags::MNT_DETACH).unwrap();
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let disk = dir.path().join("disk");
    std::fs::create_dir(&disk).unwrap();
    let size = Some("size=512k");
    mount(Some("tmpfs"), &disk, Some("tmpfs"), MsFlags::empty(), size).unwrap();
    let mounted = Mounted(disk.clone());
    let mut scene = Scene::at(dir, disk.join("container"), "exit 9", LogConfig::default());
    scene.create();
    scene.start();
    // Whether this is before or after the end, there is no room for more.
    let filled = std::fs::write(disk.join("filler"), vec![0u8; 1024 * 1024]);
    assert!(filled.is_err(), "the disk is not full");

    assert_eq!(scene.end().exit_code, Some(9));
    // The disk goes away before the folder it is mounted in.
    let dir = std::mem::replace(&mut scene.dir, tempfile::tempdir().unwrap());
    drop(scene);
    drop(mounted);
    let path = dir.path().to_path_buf();
    drop(dir);
    assert!(!path.exists());
}
