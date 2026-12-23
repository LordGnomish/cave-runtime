// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Container log v2 — kubelet-style tagged line format.
//!
//! The CRI specifies a single line format that the kubelet parses out of
//! container log files (kubernetes/cri-api `LogTag` and `ParseCRILog`):
//!
//! ```text
//! 2024-04-26T12:00:00.123456789Z stdout F hello world
//! ```
//!
//! Fields:
//! - RFC3339Nano timestamp (UTC).
//! - Stream tag (`stdout` or `stderr`).
//! - Log tag — `F` for a full line, `P` for a partial line that was split
//!   because it exceeded the runtime's per-line buffer (16 KiB in
//!   containerd) and is continued by the next entry.
//! - Message body — the bytes the container wrote, trailing newline
//!   stripped.
//!
//! This module:
//! - Encodes/decodes the tagged-line format.
//! - Writes the output of a container as it comes ([`LogWriter`]).
//! - Reads filtered tails honouring `LogOptions { follow, since_time,
//!   until_time, tail_lines, limit_bytes }`.
//! - Composes with `crate::logs::rotate` so rotated logs are streamed in
//!   chronological order.

use crate::error::{CriError, CriResult};
use crate::logs;
use crate::models::LogConfig;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

/// Stream tag.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Stream {
    Stdout,
    Stderr,
}

impl Stream {
    pub fn as_str(&self) -> &'static str {
        match self {
            Stream::Stdout => "stdout",
            Stream::Stderr => "stderr",
        }
    }

    pub fn parse(s: &str) -> Option<Stream> {
        match s {
            "stdout" => Some(Stream::Stdout),
            "stderr" => Some(Stream::Stderr),
            _ => None,
        }
    }
}

/// Log tag — full or partial line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LogTag {
    /// `F` — full line.
    Full,
    /// `P` — partial line; the next entry continues this one.
    Partial,
}

impl LogTag {
    pub fn as_str(&self) -> &'static str {
        match self {
            LogTag::Full => "F",
            LogTag::Partial => "P",
        }
    }

    pub fn parse(s: &str) -> Option<LogTag> {
        match s {
            "F" => Some(LogTag::Full),
            "P" => Some(LogTag::Partial),
            _ => None,
        }
    }
}

/// One parsed line in CRI tagged format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CriLogEntry {
    pub timestamp: DateTime<Utc>,
    pub stream: Stream,
    pub tag: LogTag,
    pub message: String,
}

/// Filter options for reading container logs.
///
/// Mirrors `runtime.v1.ContainerLogOptions`:
/// - `tail_lines`  — return at most N entries from the tail.
/// - `since_time`  — drop entries older than this.
/// - `until_time`  — drop entries newer than this (cave extension; not in CRI).
/// - `limit_bytes` — return at most N bytes total (truncate from the head).
/// - `follow`      — block waiting for new entries (handled by the caller).
#[derive(Debug, Clone, Default)]
pub struct LogOptions {
    pub tail_lines: Option<usize>,
    pub since_time: Option<DateTime<Utc>>,
    pub until_time: Option<DateTime<Utc>>,
    pub limit_bytes: Option<usize>,
    pub follow: bool,
}

/// Maximum bytes per encoded log line before the runtime splits with `P` tag.
/// Matches containerd's default (16 KiB).
pub const MAX_LINE_BYTES: usize = 16 * 1024;

/// Encode a single line to the tagged-line wire format.
pub fn encode_line(timestamp: DateTime<Utc>, stream: Stream, tag: LogTag, message: &str) -> String {
    format!(
        "{} {} {} {}",
        timestamp.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true),
        stream.as_str(),
        tag.as_str(),
        message
    )
}

/// Parse a single tagged line. Returns `Err` if the prefix is malformed.
pub fn parse_line(line: &str) -> CriResult<CriLogEntry> {
    // Format: <ts> <stream> <tag> <message...>
    let mut parts = line.splitn(4, ' ');
    let ts = parts
        .next()
        .ok_or_else(|| CriError::Runtime("missing timestamp in CRI log line".into()))?;
    let stream_str = parts
        .next()
        .ok_or_else(|| CriError::Runtime("missing stream in CRI log line".into()))?;
    let tag_str = parts
        .next()
        .ok_or_else(|| CriError::Runtime("missing tag in CRI log line".into()))?;
    let message = parts.next().unwrap_or("").to_string();

    let timestamp = DateTime::parse_from_rfc3339(ts)
        .map_err(|e| CriError::Runtime(format!("invalid CRI log timestamp {:?}: {}", ts, e)))?
        .with_timezone(&Utc);
    let stream = Stream::parse(stream_str)
        .ok_or_else(|| CriError::Runtime(format!("invalid CRI log stream {:?}", stream_str)))?;
    let tag = LogTag::parse(tag_str)
        .ok_or_else(|| CriError::Runtime(format!("invalid CRI log tag {:?}", tag_str)))?;

    Ok(CriLogEntry {
        timestamp,
        stream,
        tag,
        message,
    })
}

/// Append a CRI-formatted log line to `path`, splitting into multiple
/// tagged entries if the message exceeds `MAX_LINE_BYTES`.
///
/// All but the final entry get the `P` (partial) tag; the final one is
/// `F` (full). Rotation is applied via `crate::logs::rotate` if the
/// file is over `max_size_bytes`.
pub fn write_log_line(
    path: &Path,
    stream: Stream,
    message: &str,
    timestamp: DateTime<Utc>,
    max_size_bytes: u64,
    max_files: u32,
) -> CriResult<()> {
    if let Ok(meta) = std::fs::metadata(path) {
        if meta.len() >= max_size_bytes {
            logs::rotate(path, max_files)?;
        }
    }

    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(CriError::Io)?;

    let bytes = message.as_bytes();
    if bytes.len() <= MAX_LINE_BYTES {
        let line = encode_line(timestamp, stream, LogTag::Full, message);
        writeln!(file, "{}", line).map_err(CriError::Io)?;
        return Ok(());
    }

    // Split into MAX_LINE_BYTES chunks at UTF-8 boundaries.
    let mut start = 0;
    while start < bytes.len() {
        let mut end = (start + MAX_LINE_BYTES).min(bytes.len());
        // Walk back to a UTF-8 boundary.
        while end < bytes.len() && (bytes[end] & 0b1100_0000) == 0b1000_0000 {
            end -= 1;
        }
        let chunk = std::str::from_utf8(&bytes[start..end])
            .map_err(|e| CriError::Runtime(format!("invalid utf8 in log message: {}", e)))?;
        let tag = if end == bytes.len() {
            LogTag::Full
        } else {
            LogTag::Partial
        };
        let line = encode_line(timestamp, stream, tag, chunk);
        writeln!(file, "{}", line).map_err(CriError::Io)?;
        start = end;
    }
    Ok(())
}

/// Writes the output of a container to its log.
///
/// What arrives is written at once: whole lines as `F`, and what has no end
/// yet as `P`. So nothing waits in memory, but for the bytes of a character
/// that is not complete. The bytes stay what they are, whatever they are.
///
/// The writer moves the files itself when one is full, so there is no
/// moment at which a line has no file. There are at most `max_files` files
/// of `max_size_bytes` each, the current one included; the oldest lines go
/// first.
///
/// Output that cannot be written, because the disk is full or the folder is
/// gone, is given up and counted. Whoever writes to the container's output
/// is not held up, and the log goes on as soon as it can.
pub struct LogWriter {
    path: PathBuf,
    max_size: u64,
    /// How many files there are besides the current one.
    rotated: u32,
    current: Option<OpenLog>,
    /// The start of a character, per stream.
    held: [Vec<u8>; 2],
    /// Entries that go into the current file with the next write, and how
    /// many bytes of output they stand for.
    pending: Vec<u8>,
    pending_output: u64,
    lost: u64,
}

struct OpenLog {
    file: File,
    size: u64,
}

/// `.1` to `.10` are the names that are read.
const MAX_ROTATED: u32 = 10;

impl LogWriter {
    /// Continue the log at `path`, or begin it. The folder has to be there.
    pub fn open(path: &Path, config: &LogConfig) -> CriResult<Self> {
        let current = open_log(path).map_err(|e| {
            let why = format!("the log {} cannot be opened: {e}", path.display());
            CriError::Io(std::io::Error::new(e.kind(), why))
        })?;
        Ok(Self {
            path: path.to_path_buf(),
            max_size: match config.max_size_bytes {
                0 => logs::DEFAULT_MAX_SIZE,
                size => size,
            },
            rotated: config.max_files.saturating_sub(1).min(MAX_ROTATED),
            current: Some(current),
            held: Default::default(),
            pending: Vec::new(),
            pending_output: 0,
            lost: 0,
        })
    }

    /// Bytes of output that did not get into the log.
    pub fn lost_bytes(&self) -> u64 {
        self.lost
    }

    /// Write `data`, which came from `stream` just now.
    pub fn write(&mut self, stream: Stream, data: &[u8]) {
        let mut data = [
            std::mem::take(&mut self.held[stream as usize]),
            data.to_vec(),
        ]
        .concat();
        let whole = data.len() - unfinished_character(&data);
        self.held[stream as usize] = data.split_off(whole);
        self.write_entries(stream, &data);
    }

    /// Write what was held back: nothing more comes from `stream`.
    pub fn finish(&mut self, stream: Stream) {
        let rest = std::mem::take(&mut self.held[stream as usize]);
        self.write_entries(stream, &rest);
    }

    fn write_entries(&mut self, stream: Stream, data: &[u8]) {
        let time = Utc::now();
        let mut rest = data;
        while !rest.is_empty() {
            let (mut line, ended) = match rest.iter().position(|b| *b == b'\n') {
                Some(end) => (&rest[..end], true),
                None => (rest, false),
            };
            rest = &rest[(line.len() + usize::from(ended)).min(rest.len())..];
            loop {
                let (piece, more) = line.split_at(piece_length(line));
                let whole = ended && more.is_empty();
                let tag = if whole { LogTag::Full } else { LogTag::Partial };
                self.append(time, stream, tag, piece);
                line = more;
                if line.is_empty() {
                    break;
                }
            }
        }
        self.flush();
    }

    fn append(&mut self, time: DateTime<Utc>, stream: Stream, tag: LogTag, message: &[u8]) {
        let mut entry = encode_line(time, stream, tag, "").into_bytes();
        entry.extend_from_slice(message);
        entry.push(b'\n');

        let size =
            |log: &Self| log.current.as_ref().map_or(0, |c| c.size) + log.pending.len() as u64;
        // An entry that is too large for any file gets one of its own.
        if size(self) > 0 && size(self) + entry.len() as u64 > self.max_size {
            self.flush();
            if self.rotate().is_err() {
                self.lost += message.len() as u64;
                return;
            }
        }
        self.pending.extend_from_slice(&entry);
        self.pending_output += message.len() as u64;
    }

    /// Move the current file out of the way. The next write begins a new one.
    fn rotate(&mut self) -> CriResult<()> {
        if self.rotated == 0 {
            if let Some(current) = &mut self.current {
                current.file.set_len(0)?;
                current.size = 0;
            }
            return Ok(());
        }
        logs::rotate(&self.path, self.rotated)?;
        self.current = None;
        Ok(())
    }

    fn flush(&mut self) {
        use std::os::unix::fs::MetadataExt;
        if self.pending.is_empty() {
            return;
        }
        // A file that was deleted has no name any more, and nobody would
        // read what is written to it.
        let deleted = |c: &OpenLog| c.file.metadata().map_or(true, |meta| meta.nlink() == 0);
        if self.current.as_ref().is_none_or(deleted) {
            self.current = open_log(&self.path).ok();
        }
        let written = self.current.as_mut().is_some_and(|current| {
            match current.file.write_all(&self.pending) {
                Ok(()) => {
                    current.size += self.pending.len() as u64;
                    true
                }
                Err(_) => {
                    // Half an entry would spoil the next one.
                    current.file.set_len(current.size).ok();
                    false
                }
            }
        });
        if !written {
            self.lost += self.pending_output;
        }
        self.pending.clear();
        self.pending_output = 0;
    }
}

/// Open a log to add to it. Only an ordinary file is one: not what a link
/// leads to, and nothing that waits for a reader.
fn open_log(path: &Path) -> std::io::Result<OpenLog> {
    use nix::libc::{O_NOCTTY, O_NOFOLLOW, O_NONBLOCK};
    use std::os::unix::fs::{FileExt, OpenOptionsExt};
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .mode(0o640)
        .custom_flags(O_NOFOLLOW | O_NONBLOCK | O_NOCTTY)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(std::io::Error::other("it is no file"));
    }
    let mut size = meta.len();
    // Whoever wrote before may have been cut off in the middle of a line.
    let mut last = *b"\n";
    if size > 0 && file.read_at(&mut last, size - 1)? == 1 && last != *b"\n" {
        file.write_all(b"\n")?;
        size += 1;
    }
    Ok(OpenLog { file, size })
}

/// How many bytes at the end of `data` are the start of a UTF-8 character
/// whose rest is still to come.
fn unfinished_character(data: &[u8]) -> usize {
    for back in 1..=data.len().min(3) {
        let length = match data[data.len() - back] {
            0x80..=0xbf => continue,
            0xc2..=0xdf => 2,
            0xe0..=0xef => 3,
            0xf0..=0xf4 => 4,
            _ => return 0,
        };
        return if length > back { back } else { 0 };
    }
    0
}

/// How much of `line` goes into one entry: at most [`MAX_LINE_BYTES`], and
/// if it is text no half characters.
fn piece_length(line: &[u8]) -> usize {
    if line.len() <= MAX_LINE_BYTES {
        return line.len();
    }
    (MAX_LINE_BYTES - 3..=MAX_LINE_BYTES)
        .rev()
        .find(|at| line[*at] & 0b1100_0000 != 0b1000_0000)
        .unwrap_or(MAX_LINE_BYTES)
}

/// Read the tagged log lines from a single file with no filtering. A file
/// that is not there has none.
pub fn read_file(path: &Path) -> CriResult<Vec<CriLogEntry>> {
    match File::open(path) {
        Ok(file) => read_entries(file),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(vec![]),
        Err(e) => Err(e.into()),
    }
}

fn read_entries(file: File) -> CriResult<Vec<CriLogEntry>> {
    let mut reader = std::io::BufReader::new(file);
    let mut out = Vec::new();
    let mut line = Vec::new();
    while reader.read_until(b'\n', &mut line)? > 0 {
        // Without its end a line is still being written.
        if line.pop() != Some(b'\n') {
            break;
        }
        // Best-effort: skip lines that do not parse cleanly.
        if let Ok(entry) = parse_line(&String::from_utf8_lossy(&line)) {
            out.push(entry);
        }
        line.clear();
    }
    Ok(out)
}

/// Read all rotated and active logs for `path` in chronological order.
///
/// The files are opened from the newest to the oldest, which is the way
/// they move. One that moves meanwhile is met again and left out the second
/// time, and none is missed.
fn read_rotated_chain(path: &Path) -> CriResult<Vec<CriLogEntry>> {
    use std::os::unix::fs::MetadataExt;
    let stem = path.to_string_lossy();
    let names = (1..=MAX_ROTATED).map(|i| PathBuf::from(format!("{stem}.{i}")));
    let mut opened: Vec<File> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for name in std::iter::once(path.to_path_buf()).chain(names) {
        match File::open(&name) {
            Ok(file) => {
                let meta = file.metadata()?;
                if seen.insert((meta.dev(), meta.ino())) {
                    opened.push(file);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    let mut all = Vec::new();
    for file in opened.into_iter().rev() {
        all.extend(read_entries(file)?);
    }
    Ok(all)
}

/// Apply `LogOptions` filters to an in-memory entry list.
fn apply_filters(mut entries: Vec<CriLogEntry>, opts: &LogOptions) -> Vec<CriLogEntry> {
    if let Some(since) = opts.since_time {
        entries.retain(|e| e.timestamp >= since);
    }
    if let Some(until) = opts.until_time {
        entries.retain(|e| e.timestamp <= until);
    }
    if let Some(n) = opts.tail_lines {
        let len = entries.len();
        if n < len {
            entries = entries.split_off(len - n);
        }
    }
    if let Some(limit) = opts.limit_bytes {
        // Truncate from the head: keep the *latest* bytes.
        let mut total: usize = entries.iter().map(|e| e.message.len()).sum();
        while total > limit && !entries.is_empty() {
            total -= entries.first().map(|e| e.message.len()).unwrap_or(0);
            entries.remove(0);
        }
    }
    entries
}

/// Read tagged logs honouring `LogOptions`. `follow` is *not* implemented
/// here — the route layer is responsible for streaming in that mode.
pub fn read_logs(path: &Path, opts: &LogOptions) -> CriResult<Vec<CriLogEntry>> {
    let entries = read_rotated_chain(path)?;
    Ok(apply_filters(entries, opts))
}

/// Stitch consecutive `Partial` entries back into single logical lines for
/// presentation (kubelet does this when serving `kubectl logs`).
/// Remove a log together with the files it was rotated to.
pub(crate) fn remove_logs(path: &Path) -> CriResult<()> {
    let stem = path.to_string_lossy();
    let names = (1..=MAX_ROTATED).map(|i| PathBuf::from(format!("{stem}.{i}")));
    for name in std::iter::once(path.to_path_buf()).chain(names) {
        match std::fs::remove_file(&name) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    }
    Ok(())
}

pub fn stitch_partials(entries: Vec<CriLogEntry>) -> Vec<CriLogEntry> {
    let mut out: Vec<CriLogEntry> = Vec::with_capacity(entries.len());
    let mut buf: Option<CriLogEntry> = None;
    for e in entries {
        match buf.take() {
            None => {
                if e.tag == LogTag::Full {
                    out.push(e);
                } else {
                    buf = Some(e);
                }
            }
            Some(mut prev) => {
                if prev.stream == e.stream {
                    prev.message.push_str(&e.message);
                    prev.timestamp = e.timestamp;
                    prev.tag = e.tag;
                    if e.tag == LogTag::Full {
                        out.push(prev);
                    } else {
                        buf = Some(prev);
                    }
                } else {
                    // Stream switched mid-partial — emit prev as-is.
                    out.push(prev);
                    if e.tag == LogTag::Full {
                        out.push(e);
                    } else {
                        buf = Some(e);
                    }
                }
            }
        }
    }
    if let Some(b) = buf {
        out.push(b);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::LogConfig;
    use chrono::TimeZone;
    use tempfile::tempdir;

    fn ts(unix: i64) -> DateTime<Utc> {
        Utc.timestamp_opt(unix, 0).unwrap()
    }

    // ── Stream and LogTag ─────────────────────────────────────────────────────

    #[test]
    fn stream_parse_known() {
        assert_eq!(Stream::parse("stdout"), Some(Stream::Stdout));
        assert_eq!(Stream::parse("stderr"), Some(Stream::Stderr));
        assert_eq!(Stream::parse("other"), None);
    }

    #[test]
    fn log_tag_parse_known() {
        assert_eq!(LogTag::parse("F"), Some(LogTag::Full));
        assert_eq!(LogTag::parse("P"), Some(LogTag::Partial));
        assert_eq!(LogTag::parse("X"), None);
    }

    // ── encode/parse roundtrip ────────────────────────────────────────────────

    #[test]
    fn encode_then_parse_roundtrip() {
        let when = Utc.with_ymd_and_hms(2024, 4, 26, 12, 0, 0).unwrap();
        let line = encode_line(when, Stream::Stdout, LogTag::Full, "hello world");
        let parsed = parse_line(&line).unwrap();
        assert_eq!(parsed.timestamp, when);
        assert_eq!(parsed.stream, Stream::Stdout);
        assert_eq!(parsed.tag, LogTag::Full);
        assert_eq!(parsed.message, "hello world");
    }

    #[test]
    fn encode_uses_rfc3339nano() {
        let when = Utc.timestamp_nanos(1_700_000_000_123_456_789);
        let line = encode_line(when, Stream::Stderr, LogTag::Partial, "x");
        // Should contain nanosecond precision and the Z suffix.
        assert!(
            line.contains(".123456789Z"),
            "missing nano precision: {}",
            line
        );
        assert!(line.contains(" stderr P "));
    }

    #[test]
    fn parse_line_with_spaces_in_message() {
        let line = "2024-04-26T12:00:00.000000000Z stdout F hello there many spaces";
        let p = parse_line(line).unwrap();
        assert_eq!(p.message, "hello there many spaces");
    }

    #[test]
    fn parse_line_missing_message_yields_empty_string() {
        let line = "2024-04-26T12:00:00.000000000Z stdout F";
        let p = parse_line(line).unwrap();
        assert_eq!(p.message, "");
    }

    #[test]
    fn parse_line_invalid_timestamp_errors() {
        assert!(parse_line("notadate stdout F hi").is_err());
    }

    #[test]
    fn parse_line_invalid_stream_errors() {
        assert!(parse_line("2024-04-26T12:00:00.000000000Z weird F hi").is_err());
    }

    #[test]
    fn parse_line_invalid_tag_errors() {
        assert!(parse_line("2024-04-26T12:00:00.000000000Z stdout X hi").is_err());
    }

    // ── write_log_line / read_file ────────────────────────────────────────────

    #[test]
    fn write_then_read_single_line() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("c.log");
        write_log_line(
            &path,
            Stream::Stdout,
            "first",
            ts(1_700_000_000),
            u64::MAX,
            5,
        )
        .unwrap();
        let entries = read_file(&path).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].message, "first");
        assert_eq!(entries[0].tag, LogTag::Full);
    }

    #[test]
    fn write_long_message_splits_with_partial_tag() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("c.log");
        let big = "x".repeat(MAX_LINE_BYTES * 2 + 7);
        write_log_line(&path, Stream::Stdout, &big, ts(1), u64::MAX, 5).unwrap();
        let entries = read_file(&path).unwrap();
        assert!(entries.len() >= 3);
        // All but the last must be Partial; last is Full.
        for e in &entries[..entries.len() - 1] {
            assert_eq!(e.tag, LogTag::Partial);
        }
        assert_eq!(entries.last().unwrap().tag, LogTag::Full);
        // Recombined message preserves length.
        let total: usize = entries.iter().map(|e| e.message.len()).sum();
        assert_eq!(total, big.len());
    }

    #[test]
    fn write_to_existing_file_appends() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("c.log");
        write_log_line(&path, Stream::Stdout, "a", ts(1), u64::MAX, 5).unwrap();
        write_log_line(&path, Stream::Stderr, "b", ts(2), u64::MAX, 5).unwrap();
        let entries = read_file(&path).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].message, "a");
        assert_eq!(entries[1].stream, Stream::Stderr);
    }

    #[test]
    fn read_file_nonexistent_returns_empty() {
        let dir = tempdir().unwrap();
        let entries = read_file(&dir.path().join("nope.log")).unwrap();
        assert!(entries.is_empty());
    }

    #[test]
    fn write_triggers_rotation_when_over_size() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("c.log");
        // Pre-create a file at 100 bytes.
        std::fs::write(&path, vec![b'x'; 100]).unwrap();
        write_log_line(&path, Stream::Stdout, "after", ts(1), 50, 3).unwrap();
        // Active file should be small (just the new line); .1 should exist.
        assert!(dir.path().join("c.log.1").exists());
    }

    // ── filters ───────────────────────────────────────────────────────────────

    fn seed_log(path: &Path, count: usize) {
        for i in 0..count {
            write_log_line(
                path,
                Stream::Stdout,
                &format!("line-{}", i),
                ts(1_700_000_000 + i as i64),
                u64::MAX,
                5,
            )
            .unwrap();
        }
    }

    #[test]
    fn tail_lines_filter_keeps_last_n() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("c.log");
        seed_log(&path, 10);
        let opts = LogOptions {
            tail_lines: Some(3),
            ..Default::default()
        };
        let entries = read_logs(&path, &opts).unwrap();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].message, "line-7");
        assert_eq!(entries[2].message, "line-9");
    }

    #[test]
    fn since_time_filter_drops_older_entries() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("c.log");
        seed_log(&path, 5);
        let opts = LogOptions {
            since_time: Some(ts(1_700_000_002)),
            ..Default::default()
        };
        let entries = read_logs(&path, &opts).unwrap();
        // Drops line-0 and line-1.
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].message, "line-2");
    }

    #[test]
    fn until_time_filter_drops_newer_entries() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("c.log");
        seed_log(&path, 5);
        let opts = LogOptions {
            until_time: Some(ts(1_700_000_002)),
            ..Default::default()
        };
        let entries = read_logs(&path, &opts).unwrap();
        // Keeps line-0..line-2 inclusive.
        assert_eq!(entries.len(), 3);
        assert_eq!(entries.last().unwrap().message, "line-2");
    }

    /// `limitBytes` of Kubernetes is "the number of bytes to read from the
    /// server before terminating the log output": the first ones after
    /// `tail_lines` and the times have chosen, and the last line is cut.
    #[test]
    fn a_limit_ends_the_answer_after_so_many_bytes() {
        use LogTag::{Full, Partial};
        let dir = tempdir().unwrap();
        let path = dir.path().join("c.log");
        let mut log = LogWriter::open(&path, &LogConfig::default()).unwrap();
        log.write(
            Stream::Stdout,
            b"first line\nsecond line\nthe third and last line\n",
        );
        let limited = |limit_bytes: usize, tail_lines: Option<usize>| {
            let opts = LogOptions {
                limit_bytes: Some(limit_bytes),
                tail_lines,
                ..Default::default()
            };
            let entries = read_logs(&path, &opts).unwrap().into_iter();
            entries.map(|e| (e.message, e.tag)).collect::<Vec<_>>()
        };
        let (first, second) = (
            ("first line".to_string(), Full),
            ("second line".to_string(), Full),
        );
        let cut = |text: &str| (text.to_string(), Partial);
        assert_eq!(limited(0, None), []);
        assert_eq!(limited(4, None), [cut("firs")]);
        assert_eq!(limited(10, None), [first.clone()]);
        // The end of a line is one byte.
        assert_eq!(limited(11, None), [first.clone()]);
        assert_eq!(limited(15, None), [first.clone(), cut("seco")]);
        assert_eq!(limited(30, None), [first, second.clone(), cut("the thi")]);
        assert_eq!(limited(15, Some(2)), [second, cut("the")]);
        assert_eq!(limited(1000, None).len(), 3);

        // No half characters.
        log.write(Stream::Stdout, "ünï\n".as_bytes());
        assert_eq!(limited(4, Some(1)), [cut("ün")]);
        assert_eq!(limited(1, Some(1)), []);
    }

    #[test]
    fn combined_since_and_tail_intersect() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("c.log");
        seed_log(&path, 10);
        let opts = LogOptions {
            since_time: Some(ts(1_700_000_005)),
            tail_lines: Some(2),
            ..Default::default()
        };
        let entries = read_logs(&path, &opts).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].message, "line-8");
        assert_eq!(entries[1].message, "line-9");
    }

    #[test]
    fn options_defaults_return_all() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("c.log");
        seed_log(&path, 3);
        let entries = read_logs(&path, &LogOptions::default()).unwrap();
        assert_eq!(entries.len(), 3);
    }

    #[test]
    fn read_logs_includes_rotated_files() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("c.log");
        // Write to .1 (rotated) and active.
        write_log_line(
            &PathBuf::from(format!("{}.1", path.display())),
            Stream::Stdout,
            "old",
            ts(1),
            u64::MAX,
            5,
        )
        .unwrap();
        write_log_line(&path, Stream::Stdout, "new", ts(2), u64::MAX, 5).unwrap();
        let entries = read_logs(&path, &LogOptions::default()).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].message, "old"); // chronological
        assert_eq!(entries[1].message, "new");
    }

    // ── stitch_partials ───────────────────────────────────────────────────────

    #[test]
    fn stitch_combines_partial_then_full() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("c.log");
        let big = "y".repeat(MAX_LINE_BYTES + 5);
        write_log_line(&path, Stream::Stdout, &big, ts(1), u64::MAX, 5).unwrap();
        let raw = read_file(&path).unwrap();
        assert!(raw.len() >= 2);
        let stitched = stitch_partials(raw);
        assert_eq!(stitched.len(), 1);
        assert_eq!(stitched[0].message.len(), big.len());
        assert_eq!(stitched[0].tag, LogTag::Full);
    }

    #[test]
    fn stitch_emits_partial_when_stream_switches() {
        let entries = vec![
            CriLogEntry {
                timestamp: ts(1),
                stream: Stream::Stdout,
                tag: LogTag::Partial,
                message: "abc".into(),
            },
            CriLogEntry {
                timestamp: ts(2),
                stream: Stream::Stderr,
                tag: LogTag::Full,
                message: "ERR".into(),
            },
        ];
        let out = stitch_partials(entries);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].stream, Stream::Stdout);
        assert_eq!(out[0].message, "abc");
        assert_eq!(out[1].stream, Stream::Stderr);
        assert_eq!(out[1].message, "ERR");
    }

    /// Output without a single end of a line does not become one line that
    /// is as long as the log.
    #[test]
    fn pieces_are_put_together_up_to_a_length() {
        use LogTag::{Full, Partial};
        let mut stitcher = Stitcher::up_to(5);
        let mut lines = Vec::new();
        for (message, tag) in [
            ("ab", Partial),
            ("cde", Partial),
            ("f", Partial),
            ("ghi", Full),
            ("whole, and longer than that", Full),
            ("j", Partial),
        ] {
            let entry = CriLogEntry {
                timestamp: ts(1),
                stream: Stream::Stdout,
                tag,
                message: message.into(),
            };
            stitcher.add(entry, &mut lines);
        }
        lines.extend(stitcher.rest());
        assert_eq!(stitcher.rest(), None);
        let lines: Vec<_> = lines.iter().map(|l| (l.message.as_str(), l.tag)).collect();
        let whole = ("whole, and longer than that", Full);
        assert_eq!(
            lines,
            [("abcde", Partial), ("fghi", Full), whole, ("j", Partial)]
        );
    }

    #[test]
    fn stitch_passthrough_for_full_lines() {
        let entries = vec![
            CriLogEntry {
                timestamp: ts(1),
                stream: Stream::Stdout,
                tag: LogTag::Full,
                message: "a".into(),
            },
            CriLogEntry {
                timestamp: ts(2),
                stream: Stream::Stdout,
                tag: LogTag::Full,
                message: "b".into(),
            },
        ];
        let out = stitch_partials(entries.clone());
        assert_eq!(out.len(), 2);
        assert_eq!(out, entries);
    }

    // ── unicode boundary safety ───────────────────────────────────────────────

    #[test]
    fn write_long_unicode_message_stays_valid_utf8() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("c.log");
        // 4-byte UTF-8 char repeated until we cross the split threshold.
        let s = "🌊".repeat(MAX_LINE_BYTES); // each is 4 bytes → 64 KiB
        write_log_line(&path, Stream::Stdout, &s, ts(1), u64::MAX, 5).unwrap();
        let raw = read_file(&path).unwrap();
        let stitched = stitch_partials(raw);
        assert_eq!(stitched.len(), 1);
        assert_eq!(stitched[0].message, s);
    }

    // ── reading what a container writes ───────────────────────────────────────

    /// A container writes bytes. A line that is no UTF-8 is shown with
    /// replacement characters, and the lines after it are read.
    #[test]
    fn bytes_that_are_no_text_do_not_end_the_reading() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("c.log");
        let mut content = b"2024-04-26T12:00:00Z stdout F a\xff\xfeb\n".to_vec();
        content.extend_from_slice(b"2024-04-26T12:00:01Z stdout F after\n");
        std::fs::write(&path, content).unwrap();
        let entries = read_file(&path).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].message, "a\u{fffd}\u{fffd}b");
        assert_eq!(entries[1].message, "after");
    }

    /// The end of a file that is being written can be half a line.
    #[test]
    fn a_line_that_is_still_being_written_is_not_read() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("c.log");
        std::fs::write(
            &path,
            "2024-04-26T12:00:00Z stdout F whole\n2024-04-26T12:00:01Z stdout F ha",
        )
        .unwrap();
        let entries = read_file(&path).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].message, "whole");
    }

    // ── LogWriter ─────────────────────────────────────────────────────────────

    fn small(max_size_bytes: u64, max_files: u32) -> LogConfig {
        LogConfig {
            max_size_bytes,
            max_files,
        }
    }

    /// Stream, tag and message of everything in the log at `path`.
    fn written(path: &Path) -> Vec<(Stream, LogTag, String)> {
        read_logs(path, &LogOptions::default())
            .unwrap()
            .into_iter()
            .map(|e| (e.stream, e.tag, e.message))
            .collect()
    }

    /// Output is written when it comes. What is not a whole line yet is a
    /// partial one, so nothing waits in memory.
    #[test]
    fn a_writer_writes_output_as_it_comes() {
        use LogTag::{Full, Partial};
        use Stream::{Stderr, Stdout};
        let dir = tempdir().unwrap();
        let path = dir.path().join("c.log");
        let mut log = LogWriter::open(&path, &LogConfig::default()).unwrap();
        log.write(Stdout, b"one\ntw");
        assert_eq!(
            written(&path),
            [
                (Stdout, Full, "one".into()),
                (Stdout, Partial, "tw".to_string())
            ]
        );
        log.write(Stderr, b"wrong\n");
        log.write(Stdout, b"o\n\nthree");
        log.write(Stdout, b"\n");
        log.write(Stdout, b"no end");
        log.finish(Stdout);
        assert_eq!(
            written(&path)[2..],
            [
                (Stderr, Full, "wrong".to_string()),
                (Stdout, Full, "o".into()),
                (Stdout, Full, "".into()),
                (Stdout, Partial, "three".into()),
                (Stdout, Full, "".into()),
                (Stdout, Partial, "no end".into()),
            ]
        );
        assert_eq!(log.lost_bytes(), 0);
        let mode = {
            use std::os::unix::fs::PermissionsExt;
            std::fs::metadata(&path).unwrap().permissions().mode()
        };
        assert_eq!(mode & 0o777, 0o640, "a log is not for everybody");
    }

    #[test]
    fn a_writer_keeps_bytes_as_they_are() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("c.log");
        let mut log = LogWriter::open(&path, &LogConfig::default()).unwrap();
        log.write(Stream::Stdout, b"\xff\x00\xfe\r\nnext\n");
        let content = std::fs::read(&path).unwrap();
        let first = content.split(|b| *b == b'\n').next().unwrap();
        assert!(first.ends_with(b" stdout F \xff\x00\xfe\r"));
        assert_eq!(written(&path)[1].2, "next");
    }

    /// A character that arrives in two pieces is written in one, or every
    /// reader that looks at one line at a time sees two broken halves.
    #[test]
    fn a_writer_does_not_split_a_character() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("c.log");
        let mut log = LogWriter::open(&path, &LogConfig::default()).unwrap();
        let wave = "🌊".as_bytes();
        log.write(Stream::Stdout, &[b"a", &wave[..3]].concat());
        log.write(Stream::Stdout, &[&wave[3..], b"b\n"].concat());
        // Only the beginning of one: it is written after all.
        log.write(Stream::Stdout, &wave[..2]);
        log.finish(Stream::Stdout);
        let messages: Vec<String> = written(&path).into_iter().map(|e| e.2).collect();
        assert_eq!(messages, ["a", "🌊b", "\u{fffd}"]);

        let long = "ü".repeat(MAX_LINE_BYTES);
        log.write(Stream::Stdout, format!("x{long}\n").as_bytes());
        let entries = written(&path).split_off(3);
        assert!(entries.len() >= 3);
        assert!(entries.iter().all(|e| e.2.len() <= MAX_LINE_BYTES));
        let whole: String = entries.into_iter().map(|e| e.2).collect();
        assert_eq!(whole, format!("x{long}"));
    }

    fn numbers(path: &Path) -> Vec<u32> {
        let entries = written(path).into_iter();
        entries.map(|(_, _, m)| m.parse().unwrap()).collect()
    }

    #[test]
    fn rotation_loses_nothing_and_keeps_the_limit() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("c.log");
        let mut log = LogWriter::open(&path, &small(2_000, 10)).unwrap();
        for n in 0..300u32 {
            log.write(Stream::Stdout, format!("{n}\n").as_bytes());
        }
        assert_eq!(numbers(&path), (0..300).collect::<Vec<_>>());
        let files: Vec<u64> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().metadata().unwrap().len())
            .collect();
        assert!(files.len() > 5, "{files:?}");
        assert!(files.iter().all(|len| *len <= 2_000), "{files:?}");

        // With fewer files the oldest lines go, and never any in between.
        let path = dir.path().join("few.log");
        let mut log = LogWriter::open(&path, &small(2_000, 3)).unwrap();
        for n in 0..1_000u32 {
            log.write(Stream::Stdout, format!("{n}\n").as_bytes());
        }
        let kept = numbers(&path);
        assert_eq!(kept, (1_000 - kept.len() as u32..1_000).collect::<Vec<_>>());
        assert!(kept.len() > 80, "{}", kept.len());
        let files = std::fs::read_dir(dir.path()).unwrap();
        let few = files.filter(|e| {
            let name = e.as_ref().unwrap().file_name();
            name.to_string_lossy().starts_with("few.log")
        });
        assert_eq!(few.count(), 3);

        // One file is one that starts again.
        let path = dir.path().join("one.log");
        let mut log = LogWriter::open(&path, &small(2_000, 1)).unwrap();
        for n in 0..1_000u32 {
            log.write(Stream::Stdout, format!("{n}\n").as_bytes());
        }
        assert!(!dir.path().join("one.log.1").exists());
        assert_eq!(*numbers(&path).last().unwrap(), 999);
        assert_eq!(log.lost_bytes(), 0);
    }

    /// Whoever reads while the files move on sees every line once.
    #[test]
    fn reading_during_rotation_sees_every_line_once() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("c.log");
        let done = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let mut log = LogWriter::open(&path, &small(20_000, 10)).unwrap();
                for n in 0..3_000u32 {
                    log.write(Stream::Stdout, format!("{n}\n").as_bytes());
                }
                done.store(true, std::sync::atomic::Ordering::SeqCst);
            });
            loop {
                let last_round = done.load(std::sync::atomic::Ordering::SeqCst);
                let seen = numbers(&path);
                assert_eq!(seen, (0..seen.len() as u32).collect::<Vec<_>>());
                if last_round {
                    assert_eq!(seen.len(), 3_000);
                    break;
                }
            }
        });
    }

    /// Output that cannot be written is given up and counted. Holding it
    /// would fill the memory, and waiting would stop the container.
    #[test]
    fn a_log_that_cannot_be_written_is_no_obstacle() {
        let dir = tempdir().unwrap();
        let folder = dir.path().join("logs");
        std::fs::create_dir(&folder).unwrap();
        let path = folder.join("c.log");
        let mut log = LogWriter::open(&path, &small(500, 5)).unwrap();
        log.write(Stream::Stdout, b"before\n");
        std::fs::remove_dir_all(&folder).unwrap();
        for _ in 0..100 {
            log.write(Stream::Stdout, &[b'x'; 99]);
        }
        assert!(log.lost_bytes() > 9_000, "{}", log.lost_bytes());

        std::fs::create_dir(&folder).unwrap();
        let lost = log.lost_bytes();
        log.write(Stream::Stdout, b"after\n");
        assert_eq!(log.lost_bytes(), lost);
        assert_eq!(written(&path).last().unwrap().2, "after");
    }

    #[test]
    fn a_log_path_that_is_no_file_is_refused() {
        let dir = tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        std::fs::write(at("elsewhere"), b"other file").unwrap();
        std::os::unix::fs::symlink(at("elsewhere"), at("link")).unwrap();
        std::fs::create_dir(at("folder")).unwrap();
        nix::unistd::mkfifo(&at("fifo"), nix::sys::stat::Mode::S_IRWXU).unwrap();
        for name in ["link", "folder", "fifo"] {
            // Opening a fifo to write to it would wait for a reader.
            let (tx, rx) = std::sync::mpsc::channel();
            let path = at(name);
            std::thread::spawn(move || {
                tx.send(LogWriter::open(&path, &LogConfig::default()).is_err())
            });
            let refused = rx.recv_timeout(std::time::Duration::from_secs(10));
            assert_eq!(refused, Ok(true), "{name}");
        }
        assert_eq!(std::fs::read(at("elsewhere")).unwrap(), b"other file");
        // A device is not even opened: this one has no driver, and the
        // kernel would have said so.
        if some_device(&at("device")) {
            let refused = LogWriter::open(&at("device"), &LogConfig::default()).err();
            let why = refused.unwrap().to_string();
            assert!(why.ends_with("it is no ordinary file"), "{why}");
        }
    }

    /// Make a device that no driver looks after. Only root can.
    fn some_device(path: &Path) -> bool {
        use nix::sys::stat::{makedev, mknod, Mode, SFlag};
        mknod(path, SFlag::S_IFCHR, Mode::S_IRWXU, makedev(250, 99)).is_ok()
    }

    /// A container can have the folder of its log. What it puts there in the
    /// place of the log is not read, and nobody waits for it.
    #[test]
    fn only_an_ordinary_file_is_read_as_a_log() {
        let dir = tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        let line = "2024-04-26T12:00:00Z stdout F of another\n";
        std::fs::write(at("another.log"), line).unwrap();
        std::os::unix::fs::symlink(at("another.log"), at("link")).unwrap();
        std::fs::create_dir(at("folder")).unwrap();
        nix::unistd::mkfifo(&at("fifo"), nix::sys::stat::Mode::S_IRWXU).unwrap();
        let mut kinds = vec!["link", "folder", "fifo"];
        if some_device(&at("device")) {
            kinds.push("device");
        }
        for kind in kinds {
            // In the place of the log, and of one it was rotated to.
            for name in ["c.log", "c.log.3"] {
                let read = std::thread::spawn({
                    let path = at("c.log");
                    std::fs::rename(at(kind), at(name)).unwrap();
                    move || read_logs(&path, &LogOptions::default())
                });
                let begin = std::time::Instant::now();
                while !read.is_finished() && begin.elapsed().as_secs() < 10 {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                assert!(read.is_finished(), "somebody waits for {kind}");
                let why = read.join().unwrap().expect_err(kind).to_string();
                assert!(why.contains(at(name).to_str().unwrap()), "{why}");
                assert!(why.ends_with("it is no ordinary file"), "{why}");
                std::fs::rename(at(name), at(kind)).unwrap();
            }
        }
        // The same file with its own name is one.
        assert_eq!(read_file(&at("another.log")).unwrap().len(), 1);
        assert!(read_file(&at("nothing.log")).unwrap().is_empty());
    }

    /// What a reader has in memory does not depend on the size of the log,
    /// and what is asked for is all that is read.
    #[test]
    fn a_log_is_read_a_part_at_a_time() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("c.log");
        let mut log = LogWriter::open(&path, &small(400_000, 5)).unwrap();
        let numbers: Vec<String> = (0..30_000).map(|n| n.to_string()).collect();
        log.write(Stream::Stdout, (numbers.join("\n") + "\n").as_bytes());
        assert!(dir.path().join("c.log.3").exists());

        let read = |options: LogOptions| {
            let (mut parts, mut messages) = (0, Vec::new());
            for part in LogReader::open(&path, &options).unwrap() {
                let part = part.unwrap();
                // Time, stream and tag alone are 40 bytes.
                assert!(part.len() <= PART / 40, "{} entries at once", part.len());
                parts += 1;
                messages.extend(part.into_iter().map(|entry| entry.message));
            }
            (parts, messages)
        };
        let (parts, all) = read(LogOptions::default());
        assert_eq!(all, numbers);
        assert!(parts > 20, "{parts}");
        for tail in [0, 1, 7_000, 29_999, 30_000, 40_000] {
            let (_, last) = read(LogOptions {
                tail_lines: Some(tail),
                ..Default::default()
            });
            assert_eq!(
                last,
                numbers[numbers.len().saturating_sub(tail)..],
                "{tail}"
            );
        }
        let (parts, first) = read(LogOptions {
            limit_bytes: Some(3),
            ..Default::default()
        });
        assert_eq!((parts, first), (1, vec!["0".to_string(), "1".into()]));
    }

    /// Whoever wants all of a log at once has to take what it is.
    #[test]
    fn a_log_that_is_too_large_is_not_returned_at_once() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("c.log");
        let mut log = LogWriter::open(&path, &LogConfig::default()).unwrap();
        log.write(Stream::Stdout, "\n".repeat(5_000).as_bytes());
        let all = |limit| {
            let reader = LogReader::open(&path, &LogOptions::default()).unwrap();
            reader.at_once(limit)
        };
        assert_eq!(all(1 << 20).unwrap().len(), 5_000);
        // An empty line is something as well.
        let why = all(5_000).unwrap_err().to_string();
        assert!(why.contains("tail_lines"), "{why}");
    }

    /// No entry is longer than what the writer makes of a piece of a line.
    /// What is longer is left out, and the entries around it are read.
    #[test]
    fn a_line_that_is_too_long_for_an_entry_is_left_out() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("c.log");
        let longest = "x".repeat(MAX_LINE_BYTES);
        let entry = |text: &str| format!("2024-04-26T12:00:00.123456789Z stdout F {text}\n");
        let content = [
            entry("before"),
            entry(&longest.repeat(20)),
            entry(&longest),
            "y".repeat(1 << 20),
        ];
        std::fs::write(&path, content.concat()).unwrap();
        let messages: Vec<String> = written(&path).into_iter().map(|e| e.2).collect();
        assert_eq!(messages, ["before".to_string(), longest]);
    }

    /// A log goes on where it was: a file that is there is not overwritten.
    #[test]
    fn a_writer_continues_a_file_that_is_there() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("c.log");
        for part in ["1\n", "2\n"] {
            let mut log = LogWriter::open(&path, &small(100, 5)).unwrap();
            log.write(Stream::Stdout, part.as_bytes());
        }
        assert_eq!(numbers(&path), [1, 2]);
        let mut log = LogWriter::open(&path, &small(100, 5)).unwrap();
        log.write(Stream::Stdout, b"3\n");
        assert_eq!(numbers(&path), [1, 2, 3]);
        assert!(dir.path().join("c.log.1").exists(), "its size counts");
    }

    #[test]
    fn a_log_is_removed_with_what_it_was_rotated_to() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("c.log");
        for name in ["c.log", "c.log.1", "c.log.2", "c.log.x", "other.log"] {
            std::fs::write(dir.path().join(name), "").unwrap();
        }
        remove_logs(&path).unwrap();
        remove_logs(&path).unwrap();
        let names = std::fs::read_dir(dir.path()).unwrap();
        let mut names: Vec<_> = names.map(|e| e.unwrap().file_name()).collect();
        names.sort();
        assert_eq!(names, ["c.log.x", "other.log"]);
    }

    /// Reading has to come to an end where every read is an error.
    #[test]
    fn a_folder_is_no_log() {
        let dir = tempdir().unwrap();
        assert!(read_logs(dir.path(), &LogOptions::default()).is_err());
    }
}
