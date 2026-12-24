// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Runs `nft` and `conntrack`.
//!
//! A script is in a file in memory, whole before the program starts, so a
//! program never sees half of one. The programs that change something hold the
//! lock of this process as their output: when this process is gone in the
//! middle of a change, the next one waits for the end of the program.

use super::ServiceRulesError as Error;
use rustix::fs::{FlockOperation, MemfdFlags, flock, memfd_create};
use std::fs::File;
use std::io::{Seek, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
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
    pub(super) limit: Duration,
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
        let lock = open_lock(lock_file).map_err(trouble)?;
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

    #[cfg(test)]
    pub(super) fn with(program: PathBuf, lock_file: &Path) -> Self {
        Self {
            program,
            lock: open_lock(lock_file).unwrap(),
            limit: Duration::from_secs(10),
        }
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
        let output = output(&mut command, time_for(self.limit, script.len())).await?;
        if output.status.success() {
            return Ok(output);
        }
        let said = String::from_utf8_lossy(&output.stderr);
        // With 1 it ends when rules are refused; other numbers, a signal and a
        // kernel without memory say nothing about the rules.
        let trouble = ["Cannot allocate memory", "No buffer space available"];
        let is_trouble = trouble.iter().any(|text| said.contains(text));
        if output.status.code() != Some(1) || is_trouble {
            let what = said.lines().next().unwrap_or("no reason given");
            let source = std::io::Error::other(format!("{}: {}", output.status, what.trim()));
            return Err(Error::Start { source });
        }
        Err(Error::Refused {
            message: explain(&said, script),
        })
    }

    /// Loads rules: all of them, or none when one is refused.
    pub(super) async fn load(&self, script: &str) -> Result<(), Error> {
        let lock = self.lock.try_clone();
        let lock = lock.map_err(|source| Error::Start { source })?;
        self.run(&["-f", "-"], script, lock.into()).await.map(drop)
    }

    /// Whether `nft` and the kernel take a script. Nothing is changed.
    pub(super) async fn check(&self, script: &str) -> Result<(), Error> {
        let args = ["-c", "-f", "-"];
        self.run(&args, script, Stdio::null()).await.map(drop)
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

    /// The table as JSON: first the chains of the family `inet`, then the
    /// elements of `sets` and `maps`. The sets with clients are not asked for.
    /// There can be very many in them, and the kernel sends all also when only
    /// the names are wanted.
    pub(super) async fn table(
        &self,
        table: &str,
        sets: &[String],
        maps: &[String],
    ) -> Result<Vec<Vec<u8>>, Error> {
        let args = ["-j", "list", "chains", "inet"];
        let mut parts = vec![self.run(&args, "", Stdio::piped()).await?.stdout];
        let sets = sets.iter().map(|name| ("set", name));
        for (kind, name) in sets.chain(maps.iter().map(|name| ("map", name))) {
            let args = ["-j", "list", kind, "inet", table, name];
            // One that somebody removed has no elements.
            if let Ok(output) = self.run(&args, "", Stdio::piped()).await {
                parts.push(output.stdout);
            }
        }
        Ok(parts)
    }
}

/// How long a program can take: `limit`, and as much again for every megabyte
/// of its script.
fn time_for(limit: Duration, script: usize) -> Duration {
    let seconds = limit.as_secs_f64() * (1.0 + script as f64 / f64::from(1 << 20));
    Duration::try_from_secs_f64(seconds).unwrap_or(Duration::MAX)
}

/// Only this user can open the file: whoever has it open can take the lock.
fn open_lock(path: &Path) -> std::io::Result<File> {
    let mut options = File::options();
    let lock = options.create(true).append(true).mode(0o600).open(path)?;
    lock.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    Ok(lock)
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
    fn a_long_script_has_more_time() {
        let limit = Duration::from_secs(30);
        assert_eq!(time_for(limit, 0), limit);
        assert_eq!(time_for(limit, 3 << 20), 4 * limit);
        assert_eq!(time_for(Duration::MAX, 1), Duration::MAX);
    }

    #[test]
    fn what_nft_says_is_put_next_to_the_line_it_is_about() {
        let said = "/dev/stdin:2:21-28: Error: No such file or directory\nadd rule x\n   ^^^\n";
        assert_eq!(
            explain(said, "add table inet x\nadd rule inet x y accept\n"),
            "/dev/stdin:2:21-28: Error: No such file or directory in `add rule inet x y accept`"
        );
        assert_eq!(explain("", ""), "no reason given");
    }
}
