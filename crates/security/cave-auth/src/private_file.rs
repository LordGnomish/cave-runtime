// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Files that hold a secret. Nobody but their owner can read them, from the
//! moment they exist: they are made with that permission, and a umask can only
//! take some away. They have their name only when all of their text is in them.

use std::fs::{self, DirBuilder, OpenOptions, Permissions};
use std::io::{self, ErrorKind, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use uuid::Uuid;

/// Makes `folder` for its owner only, with the folders above it that are
/// missing. One that is there stays as it is.
pub fn make_folder(folder: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(folder)
}

/// Makes `file` with `text` in it. If something has the name already, it stays
/// and the error is `AlreadyExists`.
pub fn create(file: &Path, text: &str) -> io::Result<()> {
    // Unlike a rename, a link never takes the place of a file.
    write(file, text, |draft| fs::hard_link(draft, file))
}

/// Puts a file with `text` in it in the place of what has the name `file`. Who
/// opens it meanwhile gets the one or the other.
pub fn replace(file: &Path, text: &str) -> io::Result<()> {
    write(file, text, |draft| fs::rename(draft, file))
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

/// Writes `text` into a file beside `file` and lets `name` give it its name.
fn write(file: &Path, text: &str, name: impl Fn(&Path) -> io::Result<()>) -> io::Result<()> {
    let draft = file.with_extension(Uuid::new_v4().simple().to_string());
    let done = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&draft)
        .and_then(|mut opened| {
            opened.write_all(text.as_bytes())?;
            opened.sync_all()?;
            name(&draft)
        });
    let _ = fs::remove_file(&draft);
    done
}
