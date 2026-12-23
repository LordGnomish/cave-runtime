// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Reading the log of a container the way `kubectl logs` wants it, also
//! while it grows (`pkg/kubelet/kuberuntime/logs/logs.go`).

use cave_cri::log_v2::{parse_line, LogTag, Stream};
use chrono::{DateTime, SecondsFormat, Utc};
use std::collections::HashSet;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// `.1` to `.10` are the older files of a log.
const OLDER: u32 = 10;
/// How often a log that is followed is looked at.
const LOOK: Duration = Duration::from_millis(100);

/// What is wanted of a log.
#[derive(Debug, Clone, Default)]
pub struct Wanted {
    pub follow: bool,
    pub timestamps: bool,
    /// The last lines, so many of them.
    pub tail: Option<u64>,
    pub since: Option<DateTime<Utc>>,
    pub limit_bytes: Option<u64>,
    /// Only one of the two outputs.
    pub stream: Option<Stream>,
}

/// Where the text goes. `false` if nobody wants more.
pub type Sink<'a> = &'a mut dyn FnMut(Vec<u8>) -> bool;

/// The files of a log, oldest first. They are opened from the newest to the
/// oldest, which is the way they move, so none is missed.
fn open(path: &Path) -> io::Result<Vec<File>> {
    let older = (1..=OLDER).map(|n| PathBuf::from(format!("{}.{n}", path.display())));
    let mut seen = HashSet::new();
    let mut files = Vec::new();
    for name in std::iter::once(path.to_path_buf()).chain(older) {
        match File::open(name) {
            Ok(file) => {
                let meta = file.metadata()?;
                if seen.insert((meta.dev(), meta.ino())) {
                    files.push(file);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    files.reverse();
    Ok(files)
}

struct Text<'a> {
    wanted: &'a Wanted,
    /// Lines that are left out before the tail begins.
    skip: u64,
    left: Option<u64>,
    /// Whether the next entry of an output begins a line.
    begins: [bool; 2],
    skipping: [bool; 2],
}

impl Text<'_> {
    /// The text of one entry. `None` when nothing more is wanted.
    fn of(&mut self, line: &[u8]) -> Option<Vec<u8>> {
        // One that cannot be read is left out.
        let Ok(entry) = parse_line(&String::from_utf8_lossy(line)) else {
            return Some(vec![]);
        };
        let place = entry.stream as usize;
        let begins = std::mem::replace(&mut self.begins[place], entry.tag == LogTag::Full);
        if !self.is_wanted(&entry.stream, entry.timestamp) {
            return Some(vec![]);
        }
        if begins {
            self.skipping[place] = self.skip > 0;
            self.skip = self.skip.saturating_sub(1);
        }
        if self.skipping[place] {
            return Some(vec![]);
        }
        let mut text = Vec::new();
        if begins && self.wanted.timestamps {
            let time = entry.timestamp.to_rfc3339_opts(SecondsFormat::Nanos, true);
            text.extend(time.into_bytes());
            text.push(b' ');
        }
        text.extend(message(line));
        if entry.tag == LogTag::Full {
            text.push(b'\n');
        }
        if let Some(left) = &mut self.left {
            text.truncate(usize::try_from(*left).unwrap_or(usize::MAX));
            *left -= text.len() as u64;
            if *left == 0 {
                self.left = None;
                self.skip = u64::MAX;
                return Some(text).filter(|text| !text.is_empty());
            }
        }
        Some(text)
    }

    fn is_wanted(&self, stream: &Stream, at: DateTime<Utc>) -> bool {
        self.wanted
            .stream
            .as_ref()
            .is_none_or(|wanted| wanted == stream)
            && self.wanted.since.is_none_or(|since| at >= since)
    }
}

/// The bytes the container wrote: what follows the third space.
fn message(line: &[u8]) -> &[u8] {
    let mut spaces = line.iter().enumerate().filter(|(_, byte)| **byte == b' ');
    spaces.nth(2).map_or(&[], |(at, _)| &line[at + 1..])
}

/// How many lines begin in `files`, from what is wanted.
fn count(files: &[File], wanted: &Wanted) -> io::Result<u64> {
    let everything = Wanted {
        timestamps: false,
        ..wanted.clone()
    };
    let mut lines = 0;
    let mut begins = [true, true];
    for file in files {
        let mut file = file.try_clone()?;
        file.seek(SeekFrom::Start(0))?;
        let mut reader = BufReader::new(file);
        let mut line = Vec::new();
        while reader.read_until(b'\n', &mut line)? > 0 {
            if line.pop() == Some(b'\n') {
                if let Ok(entry) = parse_line(&String::from_utf8_lossy(&line)) {
                    let place = entry.stream as usize;
                    let begin = std::mem::replace(&mut begins[place], entry.tag == LogTag::Full);
                    let since = everything
                        .since
                        .is_none_or(|since| entry.timestamp >= since);
                    let of = everything
                        .stream
                        .as_ref()
                        .is_none_or(|s| *s == entry.stream);
                    lines += u64::from(begin && since && of);
                }
            }
            line.clear();
        }
    }
    Ok(lines)
}

/// Read the log at `path` into `sink`. With `follow` it goes on until the
/// container `is_over` and everything is read, or nobody listens.
pub fn read(
    path: &Path,
    wanted: &Wanted,
    is_over: &dyn Fn() -> bool,
    sink: Sink<'_>,
) -> io::Result<()> {
    let mut files = open(path)?;
    let skip = match wanted.tail {
        Some(tail) => count(&files, wanted)?.saturating_sub(tail),
        None => 0,
    };
    let mut text = Text {
        wanted,
        skip,
        left: wanted.limit_bytes,
        begins: [true, true],
        skipping: [false, false],
    };
    if wanted.limit_bytes == Some(0) {
        return Ok(());
    }
    let has_limit = wanted.limit_bytes.is_some();
    let Some(last) = files.pop() else {
        return Ok(());
    };
    // All of the older ones, and then the last one for as long as it grows.
    for mut file in files {
        file.seek(SeekFrom::Start(0))?;
        let mut reader = Lines::new(file);
        if !reader.drain(&mut text, sink)? || (has_limit && text.left.is_none()) {
            return Ok(());
        }
    }
    let mut last = last;
    last.seek(SeekFrom::Start(0))?;
    let mut reader = Lines::new(last);
    loop {
        // In this order: nothing is written after the end.
        let over = !wanted.follow || is_over();
        if !reader.drain(&mut text, sink)? || (has_limit && text.left.is_none()) {
            return Ok(());
        }
        let meta = reader.0.get_ref().metadata()?;
        let is_moved = std::fs::metadata(path)
            .is_ok_and(|now| (now.dev(), now.ino()) != (meta.dev(), meta.ino()));
        if is_moved {
            // The rest of it could have come since.
            if !reader.drain(&mut text, sink)? {
                return Ok(());
            }
            reader = next_file(path, &meta)?;
            continue;
        }
        if over || meta.nlink() == 0 {
            return Ok(());
        }
        // An empty piece finds out whether somebody still listens.
        if !sink(vec![]) {
            return Ok(());
        }
        std::thread::sleep(LOOK);
    }
}

/// The file that came after the one with `before`: there can be several new
/// ones by now.
fn next_file(path: &Path, before: &std::fs::Metadata) -> io::Result<Lines> {
    let mut files = open(path)?;
    let place = files.iter().position(|file| {
        let meta = file.metadata();
        meta.is_ok_and(|meta| (meta.dev(), meta.ino()) == (before.dev(), before.ino()))
    });
    // If it is gone, the oldest there is comes next.
    let next = place.map_or(0, |place| place + 1);
    match next < files.len() {
        true => Ok(Lines::new(files.swap_remove(next))),
        false => Ok(Lines::new(File::open(path)?)),
    }
}

struct Lines(BufReader<File>, Vec<u8>);

impl Lines {
    fn new(file: File) -> Self {
        Self(BufReader::new(file), Vec::new())
    }

    /// Everything there is now. Half a line waits for its rest. `false` if
    /// nobody wants more.
    fn drain(&mut self, text: &mut Text<'_>, sink: Sink<'_>) -> io::Result<bool> {
        let mut piece = Vec::new();
        while self.0.read_until(b'\n', &mut self.1)? > 0 {
            if self.1.last() != Some(&b'\n') {
                break;
            }
            self.1.pop();
            let more = text.of(&self.1);
            self.1.clear();
            match more {
                Some(more) => piece.extend(more),
                None => break,
            }
            if piece.len() > 32 * 1024 && !sink(std::mem::take(&mut piece)) {
                return Ok(false);
            }
        }
        Ok(piece.is_empty() || sink(piece))
    }
}
