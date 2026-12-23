// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Mounting for volumes, and taking a folder away without touching what is
//! mounted in it.

use nix::errno::Errno;
use nix::mount::{mount, umount2, MntFlags, MsFlags};
use rustix::fs::{Mode, OFlags, ResolveFlags};
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

fn failed(path: &Path, what: &str, e: impl std::fmt::Display) -> io::Error {
    io::Error::other(format!("{} {what}: {e}", path.display()))
}

/// The places in and below `folder` where something is mounted, in the order
/// in which it was. The same place is named once for every mount.
pub fn below(folder: &Path) -> io::Result<Vec<PathBuf>> {
    let folder = match std::fs::canonicalize(folder) {
        Ok(folder) => folder,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(e),
    };
    let table = std::fs::read("/proc/self/mountinfo")?;
    let lines = table.split(|byte| *byte == b'\n');
    let places = lines.filter_map(|line| line.split(|byte| *byte == b' ').nth(4));
    let places = places.map(|place| PathBuf::from(plain(place)));
    Ok(places.filter(|place| place.starts_with(&folder)).collect())
}

/// Spaces and the like are written as `\040`.
fn plain(text: &[u8]) -> std::ffi::OsString {
    let mut made = Vec::new();
    let mut rest = text;
    while let Some((first, after)) = rest.split_first() {
        let digits = after.get(..3).and_then(|d| std::str::from_utf8(d).ok());
        let code = digits.and_then(|digits| u8::from_str_radix(digits, 8).ok());
        match (first, code) {
            (b'\\', Some(code)) => {
                made.push(code);
                rest = &after[3..];
            }
            _ => {
                made.push(*first);
                rest = after;
            }
        }
    }
    std::os::unix::ffi::OsStringExt::from_vec(made)
}

pub fn is_mounted(place: &Path) -> io::Result<bool> {
    let place = match std::fs::canonicalize(place) {
        Ok(place) => place,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    Ok(below(&place)?.contains(&place))
}

/// Mount a file system in memory at `place`, with room for `bytes`.
pub fn memory(place: &Path, bytes: Option<u64>) -> io::Result<()> {
    let options = bytes.map(|bytes| format!("size={bytes}"));
    let flags = MsFlags::MS_NOSUID | MsFlags::MS_NODEV;
    mount(
        Some("tmpfs"),
        place,
        Some("tmpfs"),
        flags,
        options.as_deref(),
    )
    .map_err(|e| failed(place, "cannot be mounted", e))
}

/// Unmount everything in and below `folder`.
pub fn unmount_all(folder: &Path) -> io::Result<()> {
    // What was mounted last comes off first.
    for place in below(folder)?.into_iter().rev() {
        let flags = MntFlags::UMOUNT_NOFOLLOW;
        let done = match umount2(&place, flags) {
            // Somebody looks at it. It goes for all others now, and for them
            // when they are done.
            Err(Errno::EBUSY) => umount2(&place, flags | MntFlags::MNT_DETACH),
            done => done,
        };
        match done {
            // It went together with another one.
            Ok(()) | Err(Errno::EINVAL | Errno::ENOENT) => {}
            Err(e) => return Err(failed(&place, "cannot be unmounted", e)),
        }
    }
    Ok(())
}

/// Unmount everything below `folder`, and delete it when nothing is mounted
/// there any more. Links are deleted and not followed.
pub fn remove(folder: &Path) -> io::Result<()> {
    unmount_all(folder)?;
    if let Some(place) = below(folder)?.first() {
        return Err(failed(place, "is still mounted", "nothing is deleted"));
    }
    match std::fs::remove_dir_all(folder) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => {
            Err(failed(folder, "cannot be deleted", e))
        }
        _ => Ok(()),
    }
}

/// Open `path` in the folder `base`. Links are followed as long as they stay
/// in it; the kernel sees to that (`RESOLVE_BENEATH`, openat2(2)), so nobody
/// can change the way in between.
fn open_beneath(base: &OwnedFd, path: &Path) -> rustix::io::Result<OwnedFd> {
    rustix::fs::openat2(
        base,
        path,
        OFlags::PATH | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::BENEATH | ResolveFlags::NO_MAGICLINKS,
    )
}

fn through(file: &OwnedFd) -> PathBuf {
    format!("/proc/self/fd/{}", file.as_raw_fd()).into()
}

/// Mount the part `sub` of the folder `base` at `target`, which is made for
/// it. Folders that are missing in `base` are created if `create` allows it.
///
/// A program in the pod can change what is in the volume at any time. So the
/// part is opened once and mounted from there, and not by its path.
pub fn part(base: &Path, sub: &Path, target: &Path, create: bool) -> io::Result<()> {
    let plain = sub.components().all(|c| matches!(c, Component::Normal(_)));
    if !plain || sub.as_os_str().as_bytes().contains(&0) {
        return Err(failed(
            sub,
            "is no path in a volume",
            "it has to stay in it",
        ));
    }
    let wrong = |e: &dyn std::fmt::Display| failed(sub, "cannot be mounted", e);
    let flags = OFlags::PATH | OFlags::CLOEXEC | OFlags::DIRECTORY;
    let base = rustix::fs::open(base, flags, Mode::empty()).map_err(|e| wrong(&e))?;
    let mut so_far = PathBuf::new();
    let mut parent = None;
    for name in sub.components() {
        so_far.push(name);
        let opened = match open_beneath(&base, &so_far) {
            Err(rustix::io::Errno::NOENT) if create => {
                let parent = parent.as_ref().unwrap_or(&base);
                match rustix::fs::mkdirat(parent, name.as_os_str(), Mode::from(0o755)) {
                    // Another container of the pod was faster.
                    Ok(()) | Err(rustix::io::Errno::EXIST) => {}
                    Err(e) => return Err(wrong(&e)),
                }
                // As open as the volume itself.
                let made = open_beneath(&base, &so_far).map_err(|e| wrong(&e))?;
                let like = std::fs::metadata(through(&base))?.permissions();
                std::fs::set_permissions(through(&made), like)?;
                made
            }
            opened => opened.map_err(|e| wrong(&e))?,
        };
        parent = Some(opened);
    }
    let source = parent.ok_or_else(|| wrong(&"it is empty"))?;
    if let Some(folder) = target.parent() {
        std::fs::create_dir_all(folder)?;
    }
    // One of an earlier container.
    unmount_all(target)?;
    let is_folder = std::fs::metadata(through(&source))?.is_dir();
    if is_folder {
        if target.is_file() {
            std::fs::remove_file(target)?;
        }
        std::fs::create_dir_all(target)?;
    } else {
        if target.is_dir() {
            std::fs::remove_dir(target)?;
        }
        std::fs::File::create(target)?;
    }
    let none: Option<&str> = None;
    let flags = MsFlags::MS_BIND | MsFlags::MS_REC;
    mount(Some(&through(&source)), target, none, flags, none).map_err(|e| wrong(&e))
}

/// How many bytes the files below `folder` take, on its own file system.
pub fn usage(folder: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    let device = std::fs::symlink_metadata(folder).map(|m| m.dev()).ok();
    let mut bytes = 0;
    let mut folders = vec![folder.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
            let Ok(meta) = std::fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if Some(meta.dev()) != device {
                continue;
            }
            bytes += meta.blocks() * 512;
            if meta.is_dir() {
                folders.push(entry.path());
            }
        }
    }
    bytes
}
