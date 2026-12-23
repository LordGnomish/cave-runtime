// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Runs `nft` and `conntrack`.
//!
//! A script is in a file in memory, whole before the program starts, so a
//! program never sees half of one. The programs that change something hold the
//! lock of this process as their output: when this process is gone in the
//! middle of a change, the next one waits for the end of the program.

use super::ServiceRulesError as Error;
use super::table::Client;
use rustix::fs::{FlockOperation, MemfdFlags, flock, memfd_create};
use std::fs::File;
use std::io::{Seek, Write};
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::time::{Duration, Instant};
use tokio::process::Command;

fn program_dirs() -> Vec<String> {
    let path = std::env::var("PATH").unwrap_or_default();
    path.split(':')
        .filter(|dir| dir.starts_with('/'))
        .chain(["/usr/sbin", "/usr/bin", "/sbin", "/bin"])
        .map(String::from)
        .collect()
}

pub(super) fn find(name: &str) -> Option<PathBuf> {
    let paths = program_dirs().into_iter().map(|d| Path::new(&d).join(name));
    paths.into_iter().find(|path| path.is_file())
}

/// Runs a program to its end, or ends it when that takes too long.
pub(super) async fn output(command: &mut Command, limit: Duration) -> Result<Output, Error> {
    let child = command
        .env("LC_ALL", "C")
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|source| Error::Start { source })?;
    match tokio::time::timeout(limit, child.wait_with_output()).await {
        Ok(output) => output.map_err(|source| Error::Start { source }),
        Err(_) => Err(Error::Timeout { after: limit }),
    }
}

pub(super) struct Nft {
    program: PathBuf,
    lock: File,
    limit: Duration,
}

impl Nft {
    /// Finds the program and takes the lock. Waits a while for one that a
    /// program of an earlier run still holds.
    pub(super) async fn take(lock_file: &Path, limit: Duration) -> Result<Self, Error> {
        let program = find("nft").ok_or_else(|| Error::ProgramMissing {
            looked_in: program_dirs().join(", "),
        })?;
        let trouble = |source| Error::LockFile {
            path: lock_file.into(),
            source,
        };
        let lock = File::options()
            .create(true)
            .append(true)
            .open(lock_file)
            .map_err(trouble)?;
        let start = Instant::now();
        while let Err(error) = flock(&lock, FlockOperation::NonBlockingLockExclusive) {
            if error != rustix::io::Errno::WOULDBLOCK {
                return Err(trouble(error.into()));
            }
            if start.elapsed() >= limit {
                return Err(Error::Locked {
                    path: lock_file.into(),
                });
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Ok(Self {
            program,
            lock,
            limit,
        })
    }

    async fn run(&self, args: &[&str], script: &str, stdout: Stdio) -> Result<Output, Error> {
        let prepare = || -> std::io::Result<File> {
            let mut file = File::from(memfd_create("rules", MemfdFlags::CLOEXEC)?);
            file.write_all(script.as_bytes())?;
            file.rewind()?;
            Ok(file)
        };
        let file = prepare().map_err(|source| Error::Start { source })?;
        let mut command = Command::new(&self.program);
        command.args(args).stdin(file).stdout(stdout);
        let output = output(&mut command, self.limit).await?;
        if output.status.success() {
            return Ok(output);
        }
        Err(Error::Refused {
            message: explain(&String::from_utf8_lossy(&output.stderr), script),
        })
    }

    /// Loads rules: all of them, or none when one is refused.
    pub(super) async fn load(&self, script: &str) -> Result<(), Error> {
        let lock = self.lock.try_clone();
        let lock = lock.map_err(|source| Error::Start { source })?;
        self.run(&["-f", "-"], script, lock.into()).await.map(drop)
    }

    /// What these chains look like. Each is asked for on its own: nft 1.0.9
    /// does not find the others when one script names several.
    pub(super) async fn chains(&self, table: &str, chains: &[&str]) -> Result<String, Error> {
        let mut text = String::new();
        for chain in chains {
            let args = ["-s", "list", "chain", "inet", table, chain];
            let output = self.run(&args, "", Stdio::piped()).await?;
            text.push_str(&String::from_utf8_lossy(&output.stdout));
        }
        Ok(text)
    }

    /// The clients that belong to endpoints, from the sets of the table. None
    /// when there is no table yet.
    pub(super) async fn clients(&self, table: &str) -> Vec<Client> {
        let args = ["-j", "list", "sets", "table", "inet", table];
        let Ok(output) = self.run(&args, "", Stdio::piped()).await else {
            return Vec::new();
        };
        read_clients(&output.stdout)
    }
}

fn read_clients(json: &[u8]) -> Vec<Client> {
    let answer: serde_json::Value = serde_json::from_slice(json).unwrap_or_default();
    let mut clients = Vec::new();
    for set in answer["nftables"].as_array().into_iter().flatten() {
        let set = &set["set"];
        let Some(name) = set["name"].as_str() else {
            continue;
        };
        for element in set["elem"].as_array().into_iter().flatten() {
            let element = &element["elem"];
            let ip = element["val"].as_str().and_then(|ip| ip.parse().ok());
            let time = |name: &str| element[name].as_u64();
            if let (Some(ip), Some(timeout), Some(expires)) = (ip, time("timeout"), time("expires"))
            {
                clients.push(Client {
                    set: name.into(),
                    ip,
                    timeout,
                    expires,
                });
            }
        }
    }
    clients
}

/// What `nft` said, in one line, with the start of the line it said it about.
fn explain(said: &str, script: &str) -> String {
    let first = said.lines().find(|line| line.contains("Error"));
    let first = first.or(said.lines().next()).unwrap_or("no reason given");
    // "/dev/stdin:3:1-7: Error: ..."
    let number = first.split(':').nth(1).and_then(|n| n.parse().ok());
    let line = number.and_then(|n: usize| script.lines().nth(n.checked_sub(1)?));
    let mut message = first.trim().to_string();
    if let Some(line) = line {
        let line: String = line.chars().take(200).collect();
        message.push_str(&format!(" in `{line}`"));
    }
    if said.contains("Operation not permitted") {
        message.push_str(" (this needs root or CAP_NET_ADMIN)");
    }
    message
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_nft_says_is_put_next_to_the_line_it_is_about() {
        let said = "/dev/stdin:2:21-28: Error: No such file or directory\nadd rule x\n   ^^^\n";
        assert_eq!(
            explain(said, "add table inet x\nadd rule inet x y accept\n"),
            "/dev/stdin:2:21-28: Error: No such file or directory in `add rule inet x y accept`"
        );
        assert_eq!(explain("", ""), "no reason given");
    }

    #[test]
    fn clients_are_read_from_the_sets() {
        let json = br#"{"nftables": [{"metainfo": {}}, {"set": {"name": "cluster_ips4",
            "elem": ["192.0.2.1"]}}, {"set": {"name": "to4/a", "elem": [
            {"elem": {"val": "192.0.2.9", "timeout": 100, "expires": 99}}]}}]}"#;
        let client = Client {
            set: "to4/a".into(),
            ip: "192.0.2.9".parse().unwrap(),
            timeout: 100,
            expires: 99,
        };
        assert_eq!(read_clients(json), [client]);
        assert!(read_clients(b"x").is_empty());
    }
}
