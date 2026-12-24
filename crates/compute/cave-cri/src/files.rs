// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Opening files and folders in places that others write to: the layers of
//! an image, the root file system of a container, the folder of a log.
//!
//! A path says where something was. What is there now is only certain once
//! it is open, so the kernel gets the rules together with the path, and
//! what follows is done with the descriptor.

use rustix::fs::FileType;
use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::path::Path;

#[cfg(target_os = "linux")]
pub(crate) use on_linux::{open_ordinary, open_ordinary_below, Folder};

#[cfg(target_os = "linux")]
mod on_linux {
    use super::*;
    use rustix::fs::{
        fsetxattr, fsync, futimens, makedev, mknodat, openat2, statat, syncfs, AtFlags, Mode,
        OFlags, ResolveFlags, Timespec, Timestamps, XattrFlags, CWD,
    };
    use std::os::fd::{AsRawFd, OwnedFd};

    /// Open the ordinary file `path`, with `options`. Nothing else is
    /// opened: not what a link leads to, no device, and nothing that waits
    /// for somebody else.
    pub(crate) fn open_ordinary(path: &Path, options: &std::fs::OpenOptions) -> io::Result<File> {
        ordinary(
            openat2(
                CWD,
                path,
                OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
                ResolveFlags::NO_MAGICLINKS,
            )
            .map_err(explained)?,
            options,
        )
    }

    /// Open the ordinary file `name` for reading, the way a process sees it
    /// whose top folder is `top`: links are followed, and none leads out of
    /// `top`, also while a container changes them.
    pub(crate) fn open_ordinary_below(top: &Path, name: &Path) -> io::Result<File> {
        let top = File::open(top)?;
        let there = openat2(
            &top,
            name,
            OFlags::PATH | OFlags::CLOEXEC,
            Mode::empty(),
            ResolveFlags::IN_ROOT | ResolveFlags::NO_MAGICLINKS,
        );
        ordinary(
            there.map_err(explained)?,
            std::fs::OpenOptions::new().read(true),
        )
    }

    /// `there` only names a file (`O_PATH`) and has not opened it: opening a
    /// device can have an effect of its own. If it is an ordinary file, it is
    /// opened now, and it is the same one whatever has its name.
    fn ordinary(there: OwnedFd, options: &std::fs::OpenOptions) -> io::Result<File> {
        let there = File::from(there);
        if !there.metadata()?.is_file() {
            return Err(io::Error::other("it is no ordinary file"));
        }
        options.open(format!("/proc/self/fd/{}", there.as_raw_fd()))
    }

    fn explained(e: rustix::io::Errno) -> io::Error {
        if e == rustix::io::Errno::NOSYS {
            return io::Error::other("containers need Linux 5.6 or later (openat2)");
        }
        e.into()
    }

    /// A folder that is worked in through its descriptor.
    pub(crate) struct Folder(OwnedFd);

    impl Folder {
        pub(crate) fn open(path: &Path) -> io::Result<Self> {
            Self::opened(CWD, path, ResolveFlags::empty())
        }

        /// The folder `name` below this one. The kernel goes there from
        /// here, follows no link on the way and does not leave this folder.
        pub(crate) fn below(&self, name: &Path) -> io::Result<Self> {
            let here = name.as_os_str().is_empty();
            Self::opened(
                &self.0,
                if here { Path::new(".") } else { name },
                ResolveFlags::BENEATH
                    | ResolveFlags::NO_SYMLINKS
                    | ResolveFlags::NO_MAGICLINKS
                    | ResolveFlags::NO_XDEV,
            )
        }

        fn opened(
            from: impl std::os::fd::AsFd,
            name: &Path,
            resolve: ResolveFlags,
        ) -> io::Result<Self> {
            let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
            openat2(from, name, flags, Mode::empty(), resolve)
                .map(Self)
                .map_err(explained)
        }

        /// What the entry `name` of this folder is, `None` if there is none.
        pub(crate) fn kind_of(&self, name: &OsStr) -> io::Result<Option<FileType>> {
            match statat(&self.0, name, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(stat) => Ok(Some(FileType::from_raw_mode(stat.st_mode))),
                Err(rustix::io::Errno::NOENT) => Ok(None),
                Err(e) => Err(e.into()),
            }
        }

        /// Make the character device 0/0 `name`: with it overlayfs shows no
        /// entry of this name.
        pub(crate) fn make_whiteout(&self, name: &OsStr) -> io::Result<()> {
            let (kind, device) = (FileType::CharacterDevice, makedev(0, 0));
            Ok(mknodat(&self.0, name, kind, Mode::empty(), device)?)
        }

        pub(crate) fn set_attribute(&self, name: &str, value: &[u8]) -> io::Result<()> {
            Ok(fsetxattr(&self.0, name, value, XattrFlags::empty())?)
        }

        pub(crate) fn set_time(&self, seconds: u64) -> io::Result<()> {
            let time = Timespec {
                tv_sec: i64::try_from(seconds).unwrap_or(0),
                tv_nsec: 0,
            };
            let times = Timestamps {
                last_access: time,
                last_modification: time,
            };
            Ok(futimens(&self.0, &times)?)
        }

        /// Wait until everything is written that is only in memory yet of
        /// the disk this folder is on, whoever has changed it. That is one
        /// call and not one for each file. It is an error if something could
        /// not be written since this folder was opened (from Linux 5.8 on).
        pub(crate) fn flush_disk(&self) -> io::Result<()> {
            Ok(syncfs(&self.0)?)
        }

        /// Wait until the names in this folder are written to the disk.
        pub(crate) fn flush_names(&self) -> io::Result<()> {
            Ok(fsync(&self.0)?)
        }
    }
}

/// Containers need Linux; what is here serves the parts of this crate that
/// work elsewhere too, such as reading a log.
#[cfg(not(target_os = "linux"))]
pub(crate) fn open_ordinary(path: &Path, options: &std::fs::OpenOptions) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut options = options.clone();
    let file = options
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("it is no ordinary file"));
    }
    Ok(file)
}

/// Layers are unpacked in the form of overlayfs, which only Linux has: here
/// no folder is opened, so nothing else has to be done.
#[cfg(not(target_os = "linux"))]
pub(crate) enum Folder {}

#[cfg(not(target_os = "linux"))]
impl Folder {
    pub(crate) fn open(_path: &Path) -> io::Result<Self> {
        Err(io::Error::other(
            "layers are unpacked for overlayfs, which needs Linux",
        ))
    }

    pub(crate) fn below(&self, _name: &Path) -> io::Result<Self> {
        match *self {}
    }

    pub(crate) fn kind_of(&self, _name: &OsStr) -> io::Result<Option<FileType>> {
        match *self {}
    }

    pub(crate) fn make_whiteout(&self, _name: &OsStr) -> io::Result<()> {
        match *self {}
    }

    pub(crate) fn set_attribute(&self, _name: &str, _value: &[u8]) -> io::Result<()> {
        match *self {}
    }

    pub(crate) fn set_time(&self, _seconds: u64) -> io::Result<()> {
        match *self {}
    }

    pub(crate) fn flush_disk(&self) -> io::Result<()> {
        match *self {}
    }

    pub(crate) fn flush_names(&self) -> io::Result<()> {
        match *self {}
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::io::Read;
    use std::os::unix::fs::{symlink, MetadataExt};

    fn reading() -> std::fs::OpenOptions {
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        options
    }

    /// The same file as a test sees it, and nothing that only has its name.
    #[test]
    fn only_an_ordinary_file_is_opened() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        std::fs::write(at("file"), "text").unwrap();
        symlink("file", at("link")).unwrap();
        std::fs::create_dir(at("folder")).unwrap();
        nix::unistd::mkfifo(&at("fifo"), nix::sys::stat::Mode::S_IRWXU).unwrap();
        let _socket = std::os::unix::net::UnixListener::bind(at("socket")).unwrap();

        let mut text = String::new();
        let mut file = open_ordinary(&at("file"), &reading()).unwrap();
        file.read_to_string(&mut text).unwrap();
        assert_eq!(text, "text");
        // With a fifo this would wait for ever if it was opened.
        for name in ["link", "folder", "fifo", "socket"] {
            let why = open_ordinary(&at(name), &reading()).unwrap_err();
            assert!(why.to_string().contains("ordinary"), "{name}: {why}");
        }
        let why = open_ordinary(Path::new("/dev/null"), &reading()).unwrap_err();
        assert!(why.to_string().contains("ordinary"), "{why}");
        let missing = open_ordinary(&at("missing"), &reading()).unwrap_err();
        assert_eq!(missing.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn a_folder_is_reached_from_above_without_links() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        std::fs::create_dir_all(at("top/a/b")).unwrap();
        std::fs::create_dir_all(at("beside/b")).unwrap();
        symlink("../beside", at("top/out")).unwrap();
        symlink("a", at("top/in")).unwrap();
        std::fs::write(at("top/file"), "").unwrap();
        let top = Folder::open(&at("top")).unwrap();

        top.below(Path::new("a/b")).unwrap().set_time(7).unwrap();
        top.below(Path::new("")).unwrap().set_time(9).unwrap();

        let time = |name: &str| std::fs::metadata(at(name)).unwrap().mtime();
        assert_eq!((time("top/a/b"), time("top")), (7, 9));
        for name in [
            "out",
            "out/b",
            "in",
            "in/b",
            "../beside",
            "..",
            "file",
            "none",
        ] {
            assert!(top.below(Path::new(name)).is_err(), "{name}");
        }
        assert!(top.below(&at("beside")).is_err());
        assert!(Folder::open(&at("top/in")).is_err());
        let kind = |name: &str| top.kind_of(std::ffi::OsStr::new(name)).unwrap();
        assert!(kind("a").unwrap().is_dir() && kind("in").unwrap().is_symlink());
        assert!(kind("none").is_none());
    }
}
