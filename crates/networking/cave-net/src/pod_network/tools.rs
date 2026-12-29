// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The programs that change the network of the node: `ip` and `bridge` of
//! iproute2, `nft`, and `conntrack` where it is installed.

use super::error::{NetworkError, Result};
use rustix::fs::{flock, FlockOperation};
use rustix::process::{pidfd_open, pidfd_send_signal, Pid, PidfdFlags, Signal};
use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::{Seek, Write};
use std::net::IpAddr;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Mutex, PoisonError};
use std::time::{Duration, Instant};

#[derive(Debug)]
pub(crate) struct Tools {
    ip: PathBuf,
    /// Only the bridge needs these two.
    bridge: Option<PathBuf>,
    nft: Option<PathBuf>,
    conntrack: Option<PathBuf>,
    timeout: Duration,
    scripts: PathBuf,
    next_script: AtomicU64,
    conntrack_trouble: Mutex<Option<Trouble>>,
}

/// Why `conntrack` did not do its work the last time.
#[derive(Debug)]
struct Trouble {
    message: String,
    /// It gave no answer, so it is left alone until then.
    not_before: Option<Instant>,
}

/// For how long a `conntrack` that gave no answer is not tried again.
const LEFT_ALONE: Duration = Duration::from_secs(60);

impl Tools {
    /// `owner` tells the data folder from others. The scripts are kept in
    /// memory, so that rules can be loaded when the disk has no room.
    pub(crate) fn find(data_dir: &Path, owner: &str, timeout: Duration) -> Result<Self> {
        let mut scripts = Path::new("/run/cave-net").join(owner);
        if std::fs::create_dir_all(&scripts).is_err() {
            scripts = data_dir.join("scripts");
            std::fs::create_dir_all(&scripts)
                .map_err(NetworkError::io(format!("create {}", scripts.display())))?;
        }
        let tools = Self {
            ip: find("ip", "iproute2")?,
            bridge: find("bridge", "iproute2").ok(),
            nft: find("nft", "nftables").ok(),
            conntrack: find("conntrack", "conntrack").ok(),
            timeout,
            scripts,
            next_script: AtomicU64::new(0),
            conntrack_trouble: Mutex::default(),
        };
        tools.wait_for_programs_of_an_earlier_run()?;
        Ok(tools)
    }

    /// Whether all programs are there that the bridge needs.
    pub(crate) fn check(&self) -> Result<()> {
        self.bridge_program().and(self.nft_program()).map(drop)
    }

    fn bridge_program(&self) -> Result<&Path> {
        match &self.bridge {
            Some(path) => Ok(path),
            None => Err(missing("bridge", "iproute2")),
        }
    }

    fn nft_program(&self) -> Result<&Path> {
        match &self.nft {
            Some(path) => Ok(path),
            None => Err(missing("nft", "nftables")),
        }
    }

    /// The families, of those asked for, in which a table of this name is.
    pub(crate) fn tables_there<'a>(
        &self,
        name: &str,
        families: &[&'a str],
    ) -> Result<Vec<&'a str>> {
        // Without the program nobody has made one with it.
        if self.nft.is_none() {
            return Ok(Vec::new());
        }
        let answer = self.ask_nft(&["-j", "list", "tables"])?;
        let tables = answer["nftables"].as_array().cloned().unwrap_or_default();
        let is_there = |family: &str| {
            let mut tables = tables.iter().map(|t| &t["table"]);
            tables.any(|t| t["family"] == family && t["name"] == name)
        };
        Ok(families.iter().copied().filter(|f| is_there(f)).collect())
    }

    pub(crate) fn nft_table(&self, family: &str, name: &str) -> Result<serde_json::Value> {
        self.ask_nft(&["-j", "list", "table", family, name])
    }

    pub(crate) fn nft_ruleset(&self) -> Result<serde_json::Value> {
        self.ask_nft(&["-j", "list", "ruleset"])
    }

    /// Asks `ip` something; the answer is JSON.
    pub(crate) fn ask_ip(&self, args: &[&str]) -> Result<Vec<serde_json::Value>> {
        self.ask(&self.ip, args)
    }

    fn ask(&self, program: &Path, args: &[&str]) -> Result<Vec<serde_json::Value>> {
        let args: Vec<&str> = std::iter::once("-json")
            .chain(args.iter().copied())
            .collect();
        let text = self.run(program, &args)?;
        if text.trim().is_empty() {
            return Ok(Vec::new());
        }
        serde_json::from_str(&text).map_err(|e| NetworkError::Program {
            command: describe(program, &args),
            message: format!("the answer is not JSON ({e}); is this iproute2?"),
        })
    }

    /// Asks `bridge` something; the answer is JSON.
    pub(crate) fn ask_bridge(&self, args: &[&str]) -> Result<Vec<serde_json::Value>> {
        self.ask(self.bridge_program()?, args)
    }

    pub(crate) fn ip(&self, script: &str) -> Result<()> {
        self.run_script(&self.ip, &["-batch", "-"], script)
    }

    pub(crate) fn bridge(&self, script: &str) -> Result<()> {
        self.run_script(self.bridge_program()?, &["-batch", "-"], script)
    }

    /// Loads rules: all of them, or none when one is refused.
    pub(crate) fn nft(&self, script: &str) -> Result<()> {
        self.run_script(self.nft_program()?, &["-f", "-"], script)
    }

    fn ask_nft(&self, args: &[&str]) -> Result<serde_json::Value> {
        let nft = self.nft_program()?;
        let text = self.run(nft, args)?;
        serde_json::from_str(&text).map_err(|e| NetworkError::Program {
            command: describe(nft, args),
            message: format!("the answer is not JSON ({e})"),
        })
    }

    /// Why flows are not forgotten, if they are not.
    pub(crate) fn conntrack_problem(&self) -> Option<String> {
        if self.conntrack.is_none() {
            return Some("the program conntrack is not installed".into());
        }
        let trouble = self.conntrack_trouble();
        trouble.as_ref().map(|t| t.message.clone())
    }

    fn conntrack_trouble(&self) -> std::sync::MutexGuard<'_, Option<Trouble>> {
        let trouble = self.conntrack_trouble.lock();
        trouble.unwrap_or_else(PoisonError::into_inner)
    }

    /// The addresses that some flow comes from, or its answers; `None` if the
    /// program does not say.
    pub(crate) fn addresses_with_flows<'a>(
        &self,
        families: impl Iterator<Item = &'a str>,
    ) -> Option<HashSet<IpAddr>> {
        let program = self.conntrack.as_ref()?;
        if self.conntrack_is_left_alone() {
            return None;
        }
        let mut found = HashSet::new();
        for family in families {
            let flows = self.run(program, &["-L", "-f", family]).ok()?;
            let words = flows.split_whitespace();
            found.extend(words.filter_map(|w| w.strip_prefix("src=")?.parse::<IpAddr>().ok()));
        }
        Some(found)
    }

    fn conntrack_is_left_alone(&self) -> bool {
        let trouble = self.conntrack_trouble();
        let until = trouble.as_ref().and_then(|t| t.not_before);
        until.is_some_and(|until| Instant::now() < until)
    }

    /// Makes the kernel forget the flows that match. What keeps it from that
    /// is no reason for a pod to stay; `conntrack_problem` tells it.
    pub(crate) fn forget_flows(&self, filter: &[&str]) {
        let Some(program) = &self.conntrack else {
            return;
        };
        if self.conntrack_is_left_alone() {
            return;
        }
        let args: Vec<&str> = ["-D"].iter().chain(filter).copied().collect();
        let start = Instant::now();
        let error = loop {
            // It prints every flow it deletes, which can be a lot.
            let mut command = Command::new(program);
            command.args(&args).env("LC_ALL", "C").stdin(Stdio::null());
            command.stdout(Stdio::null());
            match output_within(&mut command, self.timeout) {
                Ok(output) if output.status.success() => break None,
                Ok(output) => {
                    let said = String::from_utf8_lossy(&output.stderr);
                    // Versions before 1.4.8 stop at a flow that has ended
                    // since they made their list.
                    if said.contains("such conntrack doesn't exist")
                        && start.elapsed() < self.timeout
                    {
                        continue;
                    }
                    // This is how it says that there was no such flow.
                    if said.contains("0 flow entries have been deleted") {
                        break None;
                    }
                    break Some(failure(program, &args, &output, ""));
                }
                Err(error) => break Some(error.about(&describe(program, &args))),
            }
        };
        let hangs = matches!(error, Some(NetworkError::ProgramTimeout { .. }));
        let trouble = error.map(|error| Trouble {
            message: error.to_string(),
            not_before: hangs.then(|| Instant::now() + LEFT_ALONE),
        });
        *self.conntrack_trouble() = trouble;
    }

    fn run(&self, program: &Path, args: &[&str]) -> Result<String> {
        let mut command = Command::new(program);
        command.args(args).env("LC_ALL", "C").stdin(Stdio::null());
        let output = output_within(command.stdout(Stdio::piped()), self.timeout)
            .map_err(|e| e.about(&describe(program, args)))?;
        if output.status.success() {
            return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
        }
        Err(failure(program, args, &output, ""))
    }

    fn run_script(&self, program: &Path, args: &[&str], script: &str) -> Result<()> {
        let mut command = Command::new(program);
        command.args(args).env("LC_ALL", "C");
        let output = self.run_with_input(command, &describe(program, args), script)?;
        if output.status.success() {
            return Ok(());
        }
        Err(failure(program, args, &output, script))
    }

    /// Runs a program that changes something. It reads what to do from a file
    /// that it holds locked for as long as it runs, also when this process is
    /// gone by then, so that the next one can wait for its end.
    pub(crate) fn run_with_input(
        &self,
        mut command: Command,
        what: &str,
        input: &str,
    ) -> Result<Output> {
        let number = self.next_script.fetch_add(1, Ordering::Relaxed);
        let path = self.scripts.join(number.to_string());
        let prepare = || -> std::io::Result<File> {
            let mut file = OpenOptions::new()
                .create_new(true)
                .read(true)
                .write(true)
                .mode(0o600)
                .open(&path)?;
            flock(&file, FlockOperation::NonBlockingLockExclusive)?;
            file.write_all(input.as_bytes())?;
            file.rewind()?;
            Ok(file)
        };
        let result = prepare()
            .map_err(NetworkError::io(format!("write {}", path.display())))
            .and_then(|file| {
                command.stdin(file);
                output_within(command.stdout(Stdio::piped()), self.timeout)
                    .map_err(|e| e.about(what))
            });
        let _ = std::fs::remove_file(&path);
        result
    }

    fn wait_for_programs_of_an_earlier_run(&self) -> Result<()> {
        let trouble = |e| NetworkError::Io {
            what: format!("look into {}", self.scripts.display()),
            source: e,
        };
        let start = Instant::now();
        for file in std::fs::read_dir(&self.scripts).map_err(trouble)? {
            let path = file.map_err(trouble)?.path();
            let script = File::open(&path).map_err(trouble)?;
            while let Err(e) = flock(&script, FlockOperation::NonBlockingLockExclusive) {
                if e != rustix::io::Errno::WOULDBLOCK {
                    return Err(trouble(e.into()));
                }
                // It had its time when it was started, and now it had it again.
                if start.elapsed() > self.timeout {
                    end_readers_of(&path);
                }
                if start.elapsed() > self.timeout + Duration::from_secs(1) {
                    return Err(NetworkError::ProgramStillRuns(path));
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            std::fs::remove_file(&path).map_err(trouble)?;
        }
        Ok(())
    }
}

enum RunError {
    Start(std::io::Error),
    Timeout(Duration),
}

impl RunError {
    fn about(self, command: &str) -> NetworkError {
        match self {
            Self::Start(source) => NetworkError::Io {
                what: format!("run {command}"),
                source,
            },
            Self::Timeout(after) => NetworkError::ProgramTimeout {
                command: command.into(),
                seconds: after.as_secs(),
            },
        }
    }
}

/// Ends every process that has this file open. Only a program that was started
/// with it can have: it is nobody else's, in a folder of our own.
fn end_readers_of(path: &Path) {
    let Ok(processes) = std::fs::read_dir("/proc") else {
        return;
    };
    let Ok(path) = path.canonicalize() else {
        return;
    };
    for process in processes.flatten() {
        let number = process.file_name().to_string_lossy().parse().ok();
        let Some(pid) = number.and_then(Pid::from_raw) else {
            continue;
        };
        if pid == rustix::process::getpid() {
            continue;
        }
        // Held before it is looked at, so that it is the same one afterwards.
        let Ok(held) = pidfd_open(pid, PidfdFlags::empty()) else {
            continue;
        };
        let Ok(files) = std::fs::read_dir(process.path().join("fd")) else {
            continue;
        };
        let mut files = files.flatten();
        if files.any(|f| std::fs::read_link(f.path()).is_ok_and(|to| to == path)) {
            tracing::warn!(%pid, "ended a program of an earlier run that did not come to its end");
            let _ = pidfd_send_signal(held, Signal::KILL);
        }
    }
}

/// Runs a program to its end, or stops it, and all it has started, when that
/// takes too long.
fn output_within(
    command: &mut Command,
    timeout: Duration,
) -> std::result::Result<Output, RunError> {
    let child = command
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .map_err(RunError::Start)?;
    let pid = Pid::from_child(&child);
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || send.send(child.wait_with_output()));
    match receive.recv_timeout(timeout) {
        Ok(output) => output.map_err(RunError::Start),
        Err(_) => {
            let _ = rustix::process::kill_process_group(pid, Signal::KILL);
            Err(RunError::Timeout(timeout))
        }
    }
}

fn program_dirs() -> Vec<String> {
    let path = std::env::var("PATH").unwrap_or_default();
    path.split(':')
        .filter(|dir| dir.starts_with('/'))
        .chain(["/usr/sbin", "/usr/bin", "/sbin", "/bin"])
        .map(String::from)
        .collect()
}

fn find(name: &str, package: &'static str) -> Result<PathBuf> {
    program_dirs()
        .iter()
        .map(|dir| Path::new(dir).join(name))
        .find(|path| path.is_file())
        .ok_or_else(|| missing(name, package))
}

fn missing(name: &str, package: &'static str) -> NetworkError {
    NetworkError::ProgramMissing {
        name: name.into(),
        package,
        looked_in: program_dirs().join(", "),
    }
}

fn describe(program: &Path, args: &[&str]) -> String {
    let name = program.file_name().unwrap_or(program.as_os_str());
    format!("{} {}", name.to_string_lossy(), args.join(" "))
}

/// Puts what the program said into one line, with the line of the script it
/// said it about.
fn failure(program: &Path, args: &[&str], output: &Output, script: &str) -> NetworkError {
    let said = String::from_utf8_lossy(&output.stderr);
    let mut command = describe(program, args);
    let mut lines: Vec<&str> = Vec::new();
    for line in said.lines().map(str::trim).filter(|l| !l.is_empty()) {
        match line.strip_prefix("Command failed -:") {
            Some(number) => {
                let line = number
                    .parse::<usize>()
                    .ok()
                    .and_then(|n| script.lines().nth(n.saturating_sub(1)));
                if let Some(line) = line {
                    let name = program.file_name().unwrap_or(program.as_os_str());
                    command = format!("{} {line}", name.to_string_lossy());
                }
            }
            None => lines.push(line),
        }
    }
    let mut message = lines.join("; ");
    if message.is_empty() {
        message = output.status.to_string();
    }
    if message.contains("Operation not permitted") || message.contains("Permission denied") {
        message.push_str(" (this needs root or CAP_NET_ADMIN)");
    }
    NetworkError::Program { command, message }
}

#[cfg(test)]
mod tests {
    use super::super::bridge::forget_flows_of;
    use super::*;

    /// What a `conntrack` that lists flows with `list` is asked to forget when
    /// the pods 10.99.0.1 to 10.99.0.6 are gone.
    fn forgotten(list: &str) -> Vec<String> {
        let dir = tempfile::tempdir().unwrap();
        let [program, asked] = ["conntrack", "asked"].map(|name| dir.path().join(name));
        let script = format!(
            "#!/bin/sh\n[ $1 = -D ] || {{ {list}; exit; }}\necho \"$4 $5\" >> {}\n",
            asked.display()
        );
        let mut options = OpenOptions::new();
        options.create_new(true).write(true).mode(0o755);
        let mut file = options.open(&program).unwrap();
        file.write_all(script.as_bytes()).unwrap();
        drop(file);
        // A program that another test starts at this moment has the file open
        // until it runs, and as long it cannot be run itself.
        while let Err(error) = Command::new(&program).arg("-L").output() {
            assert_eq!(error.kind(), std::io::ErrorKind::ExecutableFileBusy);
            std::thread::sleep(Duration::from_millis(1));
        }
        let tools = Tools {
            ip: PathBuf::new(),
            bridge: None,
            nft: None,
            conntrack: Some(program),
            timeout: Duration::from_secs(10),
            scripts: PathBuf::new(),
            next_script: AtomicU64::new(0),
            conntrack_trouble: Mutex::default(),
        };
        let gone: Vec<IpAddr> = (1..=6).map(|n| [10, 99, 0, n].into()).collect();
        forget_flows_of(&tools, &gone);
        let asked = std::fs::read_to_string(asked).unwrap_or_default();
        asked.lines().map(String::from).collect()
    }

    /// A flow goes to a pod or comes from one, and all others go on.
    #[test]
    fn only_pods_with_flows_are_asked_about() {
        let flow = |from: &str, to: &str| {
            format!(
                "echo 'udp 17 29 src={from} dst={to} sport=4000 dport=53 [UNREPLIED] src={to} \
                 dst={from} sport=53 dport=4000 mark=0 use=1'"
            )
        };
        let list = [
            flow("10.77.0.11", "10.99.0.2"),
            flow("10.99.0.5", "10.77.0.11"),
            flow("10.77.0.11", "10.98.0.1"),
        ];
        assert_eq!(
            forgotten(&list.join("; ")),
            [
                "--orig-src 10.99.0.2",
                "--reply-src 10.99.0.2",
                "--orig-src 10.99.0.5",
                "--reply-src 10.99.0.5",
            ]
        );
    }

    #[test]
    fn without_a_list_all_are_asked_about() {
        assert_eq!(forgotten("exit 1").len(), 12);
    }
}
