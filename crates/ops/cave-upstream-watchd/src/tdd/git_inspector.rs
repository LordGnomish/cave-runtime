// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Git inspection trait and a `git` CLI–backed implementation.
//!
//! Trait is small enough to mock in unit tests; the real implementation
//! shells out to `git` (already a system dependency for the repo).

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::tdd::stub_scan::has_the_same_code;

#[derive(Debug, Clone, PartialEq)]
pub struct CommitInfo {
    pub sha: String,
    pub subject: String,
    pub files: Vec<FileChange>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FileChange {
    pub path: PathBuf,
    pub kind: FileChangeKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileChangeKind {
    Added,
    Modified,
    Deleted,
    Renamed,
    /// Only comments of a Rust file, or how its lines are broken.
    Comments,
    Other,
}

impl FileChangeKind {
    fn from_status(s: &str) -> Self {
        match s.chars().next() {
            Some('A') => FileChangeKind::Added,
            Some('M') => FileChangeKind::Modified,
            Some('D') => FileChangeKind::Deleted,
            Some('R') => FileChangeKind::Renamed,
            _ => FileChangeKind::Other,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum GitError {
    #[error("git command failed: {0}")]
    Command(String),

    #[error("git output parse error: {0}")]
    Parse(String),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

/// Minimal git surface used by `TddAnalyzer`. Mockable for tests.
pub trait GitInspector: Send + Sync {
    /// Return commits reachable from `branch` but not from `base`,
    /// oldest-first. Empty vec if branch is at or behind base. The files of
    /// a merge commit are those it changes itself, not those it brings. Where
    /// the branch had the same content as `base`, what was before is no work of
    /// the branch any more: `base` has it already, as one commit perhaps.
    fn commits_between(&self, base: &str, branch: &str) -> Result<Vec<CommitInfo>, GitError>;

    /// Read a file as it exists at `sha`. Returns Ok(None) if the path
    /// does not exist at that commit (e.g. it was added later).
    fn read_at_commit(&self, sha: &str, path: &Path) -> Result<Option<String>, GitError>;

    /// Read a file as it exists at the working-tree tip of `branch`.
    /// Convenience for "what's in the test file as of the merge candidate".
    fn read_at_branch(&self, branch: &str, path: &Path) -> Result<Option<String>, GitError> {
        self.read_at_commit(branch, path)
    }
}

/// Shells out to the `git` CLI. Repository root is captured at
/// construction.
pub struct ShellGitInspector {
    repo: PathBuf,
}

impl ShellGitInspector {
    pub fn new<P: Into<PathBuf>>(repo: P) -> Self {
        Self { repo: repo.into() }
    }

    fn run(&self, args: &[&str]) -> Result<String, GitError> {
        let out = Command::new("git")
            .args(args)
            .current_dir(&self.repo)
            .output()?;
        if !out.status.success() {
            return Err(GitError::Command(format!(
                "git {} -> {}: {}",
                args.join(" "),
                out.status,
                String::from_utf8_lossy(&out.stderr)
            )));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    fn mark_comments(&self, sha: &str, files: &mut [FileChange]) -> Result<(), GitError> {
        let before = format!("{sha}^");
        for file in files {
            let is_rust = file.path.extension().is_some_and(|end| end == "rs");
            if file.kind != FileChangeKind::Modified || !is_rust {
                continue;
            }
            let old = self.read_at_commit(&before, &file.path)?;
            let new = self.read_at_commit(sha, &file.path)?;
            if let (Some(old), Some(new)) = (old, new) {
                if has_the_same_code(&old, &new) {
                    file.kind = FileChangeKind::Comments;
                }
            }
        }
        Ok(())
    }

    /// The newest merge commit of the branch that has the content of a commit of
    /// `base`, if everything else of the branch comes after it. Work that comes
    /// by another way may be older, and is new for `base` all the same.
    fn same_as_base(&self, base: &str, branch: &str) -> Result<Option<String>, GitError> {
        let range = format!("{base}..{branch}");
        let merges = self.run(&["log", "--merges", "--topo-order", "--format=%H %T", &range])?;
        for line in merges.lines() {
            let Some((merge, tree)) = line.split_once(' ') else {
                continue;
            };
            let Ok(joined) = self.run(&["merge-base", base, merge]) else {
                continue; // They have nothing in common.
            };
            let of_base = self.run(&["log", "-1", "--format=%T", joined.trim()])?;
            if of_base.trim() != tree {
                continue;
            }
            let without = format!("^{merge}");
            let path = format!("--ancestry-path={merge}");
            let left = self.run(&["rev-list", "--count", &range, &without])?;
            // Needs git 2.38.
            let after = self.run(&["rev-list", "--count", &path, &range, &without])?;
            if left == after {
                return Ok(Some(merge.to_string()));
            }
        }
        Ok(None)
    }
}

impl GitInspector for ShellGitInspector {
    fn commits_between(&self, base: &str, branch: &str) -> Result<Vec<CommitInfo>, GitError> {
        // `git log --reverse --pretty=format:'%H%x00%P%x00%s' base..branch`
        // %x00 = literal NUL separator so subjects with `|` survive.
        let range = format!("{}..{}", base, branch);
        let mut args = vec!["log", "--reverse", "--pretty=format:%H%x00%P%x00%s", &range];
        let same = self
            .same_as_base(base, branch)?
            .map(|sha| format!("^{sha}"));
        args.extend(same.as_deref());
        let log = self.run(&args)?;

        let mut commits = Vec::new();
        for line in log.lines() {
            if line.trim().is_empty() {
                continue;
            }
            let mut parts = line.splitn(3, '\0');
            let sha = parts
                .next()
                .ok_or_else(|| GitError::Parse(format!("missing sha: {line:?}")))?
                .trim()
                .to_string();
            let parents = parts.next().unwrap_or("").split_whitespace().count();
            let subject = parts.next().unwrap_or("").trim().to_string();

            // `git show --name-status --pretty=format: <sha>` lists touched files.
            let names = self.run(&[
                "show",
                "--name-status",
                "--pretty=format:",
                what_a_merge_shows(parents),
                &sha,
            ])?;
            let mut files = parse_name_status(&names);
            if parents == 1 {
                self.mark_comments(&sha, &mut files)?;
            }

            commits.push(CommitInfo {
                sha,
                subject,
                files,
            });
        }
        Ok(commits)
    }

    fn read_at_commit(&self, sha: &str, path: &Path) -> Result<Option<String>, GitError> {
        // `git show sha:path` — non-zero exit means path doesn't exist.
        let out = Command::new("git")
            .args(["show", &format!("{}:{}", sha, path.display())])
            .current_dir(&self.repo)
            .output()?;
        if !out.status.success() {
            // stderr usually mentions "exists on disk, but not in" or
            // "does not exist" — treat as "missing at this commit".
            return Ok(None);
        }
        Ok(Some(String::from_utf8_lossy(&out.stdout).into_owned()))
    }
}

/// The option that makes `git show` list what a commit changes itself. The work
/// that a merge brings is that of other commits, and those are judged on their
/// own; what is left is what somebody has done in the merge.
fn what_a_merge_shows(parents: usize) -> &'static str {
    match parents {
        // Compares with the merge git makes of the two parents by itself, so a
        // file that both sides changed is listed only if somebody touched it
        // up. Needs git 2.35.
        2 => "--remerge-diff",
        // Git cannot do that for more than two; this lists the files that are
        // different from those of every parent.
        3.. => "-c",
        _ => "--first-parent",
    }
}

fn parse_name_status(out: &str) -> Vec<FileChange> {
    let mut files = Vec::new();
    for line in out.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        // Format: `<status>\t<path>` or `R<score>\t<old>\t<new>`.
        let mut cols = line.split('\t');
        let status = match cols.next() {
            Some(s) => s,
            None => continue,
        };
        // For rename we take the new path (last column).
        let path = if status.starts_with('R') || status.starts_with('C') {
            // skip old path; new path is last
            cols.next();
            match cols.next() {
                Some(p) => PathBuf::from(p),
                None => continue,
            }
        } else {
            match cols.next() {
                Some(p) => PathBuf::from(p),
                None => continue,
            }
        };
        files.push(FileChange {
            path,
            kind: FileChangeKind::from_status(status),
        });
    }
    files
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_name_status_basic() {
        let out = "A\tcrates/foo/src/lib.rs\nM\tcrates/foo/Cargo.toml\nD\tdocs/old.md\n";
        let files = parse_name_status(out);
        assert_eq!(files.len(), 3);
        assert_eq!(files[0].path, PathBuf::from("crates/foo/src/lib.rs"));
        assert_eq!(files[0].kind, FileChangeKind::Added);
        assert_eq!(files[1].kind, FileChangeKind::Modified);
        assert_eq!(files[2].kind, FileChangeKind::Deleted);
    }

    #[test]
    fn parse_name_status_rename() {
        let out = "R100\tdocs/old.md\tdocs/new.md\n";
        let files = parse_name_status(out);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, PathBuf::from("docs/new.md"));
        assert_eq!(files[0].kind, FileChangeKind::Renamed);
    }

    #[test]
    fn parse_name_status_empty_lines_skipped() {
        let out = "\nA\tcrates/foo/src/lib.rs\n\n\nM\tREADME.md\n";
        let files = parse_name_status(out);
        assert_eq!(files.len(), 2);
    }
}
