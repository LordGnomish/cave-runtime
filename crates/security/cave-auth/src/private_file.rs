// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Files that hold a secret. Nobody but their owner can read them, from the
//! moment they exist: they are made with that permission, and a umask can only
//! take some away. They have their name only when all of their text is in them.
//!
//! Some file systems do not keep what they are asked for: every file has the
//! same permissions there, or belongs to the user the other side has chosen.
//! So a new file is looked at before the text is in it.

use nix::unistd::Uid;
use std::fs::{self, DirBuilder, File, Metadata, OpenOptions, Permissions};
use std::io::{self, ErrorKind, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use uuid::Uuid;

/// Who else can get at a file, by its owner and its permissions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Exposed {
    #[error("belongs to another user (uid {0})")]
    ToOwner(u32),
    #[error("is open to other users (mode {0:04o})")]
    ToOthers(u32),
}

/// Whether a file is there for the user this program runs as, and for nobody
/// else.
pub fn is_private(about: &Metadata) -> Result<(), Exposed> {
    let me = Uid::effective().as_raw();
    look(about.uid(), about.mode() & 0o7777, me)
}

fn look(owner: u32, mode: u32, me: u32) -> Result<(), Exposed> {
    if owner != me {
        return Err(Exposed::ToOwner(owner));
    }
    if mode & 0o077 != 0 {
        return Err(Exposed::ToOthers(mode));
    }
    Ok(())
}

/// Makes `folder` for its owner only, with the folders above it that are
/// missing. One that is there stays as it is.
pub fn make_folder(folder: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(folder)
}

/// Whose `folder` is, if it is neither root's nor that of the user this program
/// runs as. That user decides what is in it, whatever the files in it allow,
/// and on some systems a new file is open to whoever the folder names.
pub fn stranger_who_has(folder: &Path) -> io::Result<Option<u32>> {
    let owner = Uid::from_raw(fs::metadata(folder)?.uid());
    let known = owner.is_root() || owner == Uid::effective();
    Ok((!known).then(|| owner.as_raw()))
}

/// Makes `file` with `text` in it. If something has the name already, it stays
/// and the error is `AlreadyExists`.
pub fn create(file: &Path, text: &str) -> io::Result<()> {
    // Unlike a rename, a link never takes the place of a file.
    write(file, text, looked_at, |draft| {
        fs::hard_link(draft, file).map_err(|e| match e.kind() {
            ErrorKind::AlreadyExists => e,
            kind => {
                let why = "it gets its name by a hard link, and not every file system has them";
                io::Error::new(kind, format!("{e} ({why})"))
            }
        })
    })
}

/// Puts a file with `text` in it in the place of what has the name `file`. Who
/// opens it meanwhile gets the one or the other.
pub fn replace(file: &Path, text: &str) -> io::Result<()> {
    write(file, text, looked_at, |draft| fs::rename(draft, file))
}

/// The permissions of everybody but the owner.
const OF_OTHERS: u32 = 0o077;

/// Takes a file or a folder away from everybody but its owner, for one that
/// was made in another way, and says whether it was open. Somebody else can
/// have read it before that.
pub fn close(path: &Path) -> io::Result<bool> {
    let mode = |path| Ok::<_, io::Error>(fs::metadata(path)?.permissions().mode());
    let before = mode(path)?;
    if before & OF_OTHERS == 0 {
        return Ok(false);
    }
    fs::set_permissions(path, Permissions::from_mode(before & 0o700))?;
    // Some file systems have no permissions and say yes to this.
    if mode(path)? & OF_OTHERS != 0 {
        let why = "it is still open to other users";
        return Err(io::Error::new(ErrorKind::PermissionDenied, why));
    }
    Ok(true)
}

fn looked_at(made: &File) -> io::Result<()> {
    is_private(&made.metadata()?)
        .map_err(|exposed| io::Error::other(format!("a new file there {exposed}")))
}

/// Writes `text` into a file beside `file`, if `check` has nothing against it,
/// and lets `name` give it its name.
fn write(
    file: &Path,
    text: &str,
    check: impl Fn(&File) -> io::Result<()>,
    name: impl Fn(&Path) -> io::Result<()>,
) -> io::Result<()> {
    let draft = file.with_extension(Uuid::new_v4().simple().to_string());
    let done = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&draft)
        .and_then(|mut opened| {
            check(&opened)?;
            opened.write_all(text.as_bytes())?;
            opened.sync_all()?;
            name(&draft)
        });
    let _ = fs::remove_file(&draft);
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_private_and_what_is_not() {
        for mode in [0o600, 0o400, 0o700, 0o000] {
            assert_eq!(look(1000, mode, 1000), Ok(()), "{mode:o}");
            assert_eq!(look(0, mode, 0), Ok(()), "{mode:o}");
        }
        // The mode some file systems give to every file, and every other bit
        // for somebody else.
        for mode in [
            0o755, 0o777, 0o644, 0o640, 0o620, 0o610, 0o604, 0o602, 0o601,
        ] {
            assert_eq!(look(1000, mode, 1000), Err(Exposed::ToOthers(mode)));
        }
        for (owner, me) in [(1001, 1000), (0, 1000), (1000, 0), (65534, 0)] {
            assert_eq!(look(owner, 0o600, me), Err(Exposed::ToOwner(owner)));
        }
    }

    /// Nothing is in the file yet when the system is asked what it has made.
    #[test]
    fn what_is_not_private_never_has_the_text() {
        let folder = tempfile::TempDir::new().unwrap();
        let file = folder.path().join("some.key");
        let named = std::cell::Cell::new(false);
        let refused = write(
            &file,
            "text",
            |opened| {
                assert_eq!(opened.metadata()?.len(), 0);
                Err(io::Error::other(Exposed::ToOthers(0o755)))
            },
            |_| {
                named.set(true);
                Ok(())
            },
        );
        let reason = refused.unwrap_err().to_string();
        assert!(reason.contains("0755"), "{reason}");
        assert!(!named.get());
        assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 0);
    }

    /// The name is too long here. Where there are no links it is the same call
    /// that says no.
    #[test]
    fn a_name_that_cannot_be_given_is_explained() {
        let folder = tempfile::TempDir::new().unwrap();
        let file = folder.path().join(format!("some.{}", "k".repeat(300)));
        let refused = create(&file, "text").unwrap_err();
        assert!(refused.to_string().contains("hard link"), "{refused}");
        assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 0);
        // For whoever asks what kind of error it is, that one is not changed.
        let file = folder.path().join("some.key");
        create(&file, "text").unwrap();
        let there = create(&file, "other").unwrap_err();
        assert_eq!(there.kind(), io::ErrorKind::AlreadyExists);
    }
}
