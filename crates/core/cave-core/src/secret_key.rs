// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Keys that something is signed with, and where they come from. None is in
//! the source: whoever can read it would have them all.
//!
//! * [`from_environment`]: the value of a variable, when the operator has set
//!   it. A short one is refused.
//! * [`load`]: that value, or else the key in a file, which the first start
//!   makes. For what has to be good after the next start as well.
//! * [`SecretKey::random`]: a new key, for what does not outlive the process.
//!
//! [`in_file`] is also where the key of the server's own tokens comes from
//! (`cave_auth::signing_key`).

use rand::{TryRng, rngs::SysRng};
use std::env::VarError;
use std::ffi::OsString;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

/// RFC 7518, section 3.2: a key for HMAC with SHA-256 has at least as many
/// bits as the hash, 256.
pub const LEAST_BYTES: usize = 32;

/// A key. It does not show itself in a log.
#[derive(Clone)]
pub struct SecretKey(String);

impl SecretKey {
    /// A new key from the random source of the operating system, as
    /// hexadecimal digits.
    pub fn random() -> Result<Self, SecretKeyError> {
        let mut bytes = [0; LEAST_BYTES];
        SysRng
            .try_fill_bytes(&mut bytes)
            .map_err(|e| SecretKeyError::NoRandom(e.to_string()))?;
        Ok(Self(hex::encode(bytes)))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// What is signed with. For a key of digits these are the digits, not the
    /// number they write.
    pub fn as_bytes(&self) -> &[u8] {
        self.0.as_bytes()
    }
}

impl fmt::Debug for SecretKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretKey(..)")
    }
}

/// Where a key is from.
#[derive(Debug)]
pub enum Origin {
    /// The variable with this name.
    Environment(&'static str),
    File(PathBuf),
    /// A file that was not there before.
    NewFile(PathBuf),
}

impl fmt::Display for Origin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Environment(variable) => f.write_str(variable),
            Self::File(file) => write!(f, "{}", file.display()),
            Self::NewFile(file) => write!(f, "{}, made now", file.display()),
        }
    }
}

/// Why there is no key. No message has any part of one in it.
#[derive(Debug, thiserror::Error)]
pub enum SecretKeyError {
    #[error("{0} is not text in UTF-8")]
    NotText(&'static str),
    #[error(
        "{variable} has {bytes} bytes, and a key needs at least 32: `openssl rand -hex 32` \
         prints one"
    )]
    TooShort {
        variable: &'static str,
        bytes: usize,
    },
    #[error("{0} begins or ends with a blank or a line end, which would be a part of the key")]
    BlanksAround(&'static str),
    #[error("the operating system gives no random bytes: {0}")]
    NoRandom(String),
    #[error(
        "the folder {} belongs to another user (uid {owner}), who decides what is in it: start \
         the server as that user, or name another data folder",
        .folder.display()
    )]
    FolderOfAnotherUser { folder: PathBuf, owner: u32 },
    #[error("cannot make the key {}: {reason}", .file.display())]
    NotMade { file: PathBuf, reason: io::Error },
    #[error("the key {} {reason}", .file.display())]
    Refused { file: PathBuf, reason: Refusal },
}

/// What is wrong with a file that should have a key.
#[derive(Debug, thiserror::Error)]
pub enum Refusal {
    #[error("cannot be read: {0}")]
    Unreadable(#[from] io::Error),
    #[error("is not a file")]
    NotAFile,
    #[error(
        "belongs to another user (uid {0}), who can sign with it: start the server as that user, \
         or name another data folder"
    )]
    OfAnotherUser(u32),
    #[error(
        "is open to other users (mode {0:04o}), and whoever has read it can sign with it: delete \
         it, and the next start makes a new one, or `chmod 600` it if nobody has"
    )]
    OpenToOthers(u32),
    #[error(
        "is damaged, it should be 64 hexadecimal digits: delete it, and the next start makes a \
         new one"
    )]
    Damaged,
}

/// The key that the environment has under the name `variable`, and `None` if
/// it is not set.
pub fn from_environment(variable: &'static str) -> Result<Option<SecretKey>, SecretKeyError> {
    let value = match std::env::var(variable) {
        Ok(text) => Some(text.into()),
        Err(VarError::NotPresent) => None,
        Err(VarError::NotUnicode(value)) => Some(value),
    };
    from_value(variable, value)
}

/// [`from_environment`] with the value already read.
pub fn from_value(
    variable: &'static str,
    value: Option<OsString>,
) -> Result<Option<SecretKey>, SecretKeyError> {
    let Some(value) = value else {
        return Ok(None);
    };
    let text = value
        .into_string()
        .map_err(|_| SecretKeyError::NotText(variable))?;
    if text.trim() != text {
        return Err(SecretKeyError::BlanksAround(variable));
    }
    let bytes = text.len();
    if bytes < LEAST_BYTES {
        return Err(SecretKeyError::TooShort { variable, bytes });
    }
    Ok(Some(SecretKey(text)))
}

/// The value of `variable`, or else the key in `file`, which is made if it is
/// not there.
pub fn load(variable: &'static str, file: &Path) -> Result<(SecretKey, Origin), SecretKeyError> {
    if let Some(key) = from_environment(variable)? {
        return Ok((key, Origin::Environment(variable)));
    }
    let (key, new) = in_file(file)?;
    let origin = if new { Origin::NewFile } else { Origin::File };
    Ok((key, origin(file.to_owned())))
}

#[cfg(unix)]
pub use file::in_file;

/// There are no files here that only their owner can read, so the variable
/// has to be set.
#[cfg(not(unix))]
pub fn in_file(file: &Path) -> Result<(SecretKey, bool), SecretKeyError> {
    Err(SecretKeyError::NotMade {
        file: file.to_owned(),
        reason: io::ErrorKind::Unsupported.into(),
    })
}

#[cfg(unix)]
mod file {
    use super::{LEAST_BYTES, Refusal, SecretKey, SecretKeyError};
    use crate::private_file::{self, Exposed};
    use std::fs::{self, File};
    use std::io::{ErrorKind, Read};
    use std::path::Path;

    /// The key in `file`, and whether it is a new one, because there was none.
    /// A file that is there is never written to.
    ///
    /// A new key is read back: no start goes on with one that the next start
    /// would refuse.
    pub fn in_file(file: &Path) -> Result<(SecretKey, bool), SecretKeyError> {
        let not_made = |reason| SecretKeyError::NotMade {
            file: file.to_owned(),
            reason,
        };
        // A link that leads nowhere is something that is there.
        let there = fs::symlink_metadata(file);
        let missing = there.is_err_and(|e| e.kind() == ErrorKind::NotFound);
        // The folder of a name alone is the one the program runs in.
        let folder = match file.parent() {
            Some(folder) if folder.as_os_str().is_empty() => Path::new("."),
            Some(folder) => folder,
            None => file,
        };
        if missing {
            private_file::make_folder(folder).map_err(not_made)?;
        }
        // An error here is one that reading the file shows as well.
        if let Ok(Some(owner)) = private_file::stranger_who_has(folder) {
            let folder = folder.to_owned();
            return Err(SecretKeyError::FolderOfAnotherUser { folder, owner });
        }
        let mut new = false;
        if missing {
            let text = format!("{}\n", SecretKey::random()?.0);
            match private_file::create(file, &text) {
                Ok(()) => new = true,
                // Another start was faster, and its key is the one.
                Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
                Err(reason) => return Err(not_made(reason)),
            }
        }
        match read(file) {
            Ok(key) => Ok((key, new)),
            Err(reason) => {
                let file = file.to_owned();
                Err(SecretKeyError::Refused { file, reason })
            }
        }
    }

    fn read(file: &Path) -> Result<SecretKey, Refusal> {
        // Asked before it is opened, because a pipe would keep the start
        // waiting.
        if !fs::metadata(file)?.is_file() {
            return Err(Refusal::NotAFile);
        }
        let opened = File::open(file)?;
        private_file::is_private(&opened.metadata()?).map_err(|exposed| match exposed {
            Exposed::ToOwner(owner) => Refusal::OfAnotherUser(owner),
            Exposed::ToOthers(mode) => Refusal::OpenToOthers(mode),
        })?;
        const DIGITS: usize = 2 * LEAST_BYTES;
        let mut text = Vec::new();
        // The digits, the end of the line, and one byte that should not be
        // there.
        opened.take(DIGITS as u64 + 2).read_to_end(&mut text)?;
        let digits = text.strip_suffix(b"\n").unwrap_or(&text);
        if digits.len() != DIGITS || !digits.iter().all(u8::is_ascii_hexdigit) {
            return Err(Refusal::Damaged);
        }
        Ok(SecretKey(digits.iter().copied().map(char::from).collect()))
    }
}
