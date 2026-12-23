// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! `discover_workspace` and `crate_dirs` return no problems, so what they leave
//! out has to be in the log.
//!
//! The test is alone in its file: `tracing` decides once for the whole process
//! whether anybody listens to an event, and a test next to it that logs without
//! a listener could be the one it asks.

use cave_kernel::parity::{crate_dirs, discover_workspace};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Takes what is written to the log.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().write(bytes)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// What `work` writes to the log.
fn logged(work: impl FnOnce()) -> String {
    let log = Log::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    tracing::subscriber::with_default(subscriber, work);
    let bytes = log.0.lock().unwrap().clone();
    String::from_utf8(bytes).unwrap()
}

/// A folder for this test, removed at the end.
struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        let name = format!("parity-discovery-log-{}", std::process::id());
        let dir = std::env::temp_dir().join(name);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn write(&self, path: &str, text: &str) -> PathBuf {
        let path = self.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        path
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn warns_about(log: &str, path: &Path) -> bool {
    let path = path.display().to_string();
    log.lines()
        .any(|line| line.contains("WARN") && line.contains(&path))
}

#[test]
fn what_is_left_out_is_named_in_the_log() {
    let folder = Folder::new();
    let ws = folder.0.join("ws");
    folder.write(
        "ws/crates/ops/cave-good/parity.manifest.toml",
        "[module]\nname = \"good\"\n",
    );
    let quiet = logged(|| {
        assert_eq!(discover_workspace(&ws).len(), 1);
        assert_eq!(crate_dirs(&ws).len(), 1);
    });
    assert_eq!(quiet, "");

    let broken = folder.write("ws/crates/ops/cave-broken/parity.manifest.toml", "=");
    let log = logged(|| assert_eq!(discover_workspace(&ws).len(), 1));
    assert!(warns_about(&log, &broken), "{log}");

    // A list that cannot be made: `crates` is a file here.
    let not_a_folder = folder.write("other/crates", "text");
    let log = logged(|| assert!(crate_dirs(folder.0.join("other")).is_empty()));
    assert!(warns_about(&log, &not_a_folder), "{log}");
}
