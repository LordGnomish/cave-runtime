// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The key the server signs its own tokens with, and checks them with.
//!
//! They are HS256 tokens, so whoever has the key can make one for anybody and
//! with any role. A process has one key, and [`current`] is where everything
//! that signs or checks one of them gets it from.
//!
//! The program chooses it when it starts ([`load`], [`install`]): the value of
//! `CAVE_JWT_SECRET`, or else the key in its data folder, which the first
//! start makes. In developer mode it is one made from that
//! ([`SigningKey::for_dev_mode`]).

use hmac::{Hmac, Mac};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use serde::Serialize;
use sha2::Sha256;
use std::env::VarError;
use std::fmt;
use std::io;
use std::path::PathBuf;
use std::sync::OnceLock;

/// RFC 7518, section 3.2: a key for HS256 has at least as many bits as the
/// hash, 256.
const LEAST_BYTES: usize = 32;

static OF_THIS_PROCESS: OnceLock<SigningKey> = OnceLock::new();

/// A key for HS256. It does not show itself in a log.
#[derive(Clone)]
pub struct SigningKey(String);

impl SigningKey {
    /// The key. Its bytes are what is signed with, also where they are the
    /// digits of a number.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// A token that says `claims`.
    pub fn sign(&self, claims: &impl Serialize) -> Result<String, SigningKeyError> {
        let key = EncodingKey::from_secret(self.0.as_bytes());
        encode(&Header::new(Algorithm::HS256), claims, &key).map_err(SigningKeyError::NotSigned)
    }

    /// The key for developer mode. In that mode everybody who asks gets a
    /// token, and none of them counts after a start without it, because it is
    /// another key: the HMAC of a fixed text with this one, so that every start
    /// in developer mode has the same.
    pub fn for_dev_mode(&self) -> Self {
        let mut mac = Hmac::<Sha256>::new_from_slice(self.0.as_bytes())
            .expect("HMAC takes a key of any length");
        mac.update(b"cave-runtime: signing key for developer mode");
        Self(hex::encode(mac.finalize().into_bytes()))
    }
}

impl fmt::Debug for SigningKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SigningKey(..)")
    }
}

/// Where a key is from.
#[derive(Debug)]
pub enum Origin {
    Environment,
    File(PathBuf),
    /// A file that was not there before.
    NewFile(PathBuf),
}

impl fmt::Display for Origin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Environment => f.write_str("CAVE_JWT_SECRET"),
            Self::File(file) => write!(f, "{}", file.display()),
            Self::NewFile(file) => write!(f, "{}, made now", file.display()),
        }
    }
}

/// Why there is no key. No message has any part of one in it.
#[derive(Debug, thiserror::Error)]
pub enum SigningKeyError {
    #[error("CAVE_JWT_SECRET is not set")]
    NotSet,
    #[error(
        "CAVE_JWT_SECRET is not text in UTF-8: `openssl rand -hex 32` prints one that is, and \
         without the variable the server makes its own"
    )]
    NotText,
    #[error(
        "CAVE_JWT_SECRET has {0} bytes, and a key for HS256 needs at least 32 (RFC 7518, \
         section 3.2): `openssl rand -hex 32` prints one, and without the variable the server \
         makes its own"
    )]
    TooShort(usize),
    #[error(
        "there is no folder for the signing key: name one with --data-dir or CAVE_DATA_DIR, or \
         set CAVE_JWT_SECRET"
    )]
    NoFolder,
    #[error(
        "the folder {} belongs to another user (uid {owner}), who decides what is in it: start \
         the server as that user, name another folder with --data-dir, or set CAVE_JWT_SECRET",
        .folder.display()
    )]
    FolderOfAnotherUser { folder: PathBuf, owner: u32 },
    #[error(
        "cannot make the signing key {}: {reason}: name another folder with --data-dir, or set \
         CAVE_JWT_SECRET",
        .file.display()
    )]
    NotMade { file: PathBuf, reason: io::Error },
    #[error("the signing key {} {reason}", .file.display())]
    Refused { file: PathBuf, reason: Refusal },
    #[error("cannot sign a token: {0}")]
    NotSigned(jsonwebtoken::errors::Error),
}

/// What is wrong with a file that should have the key, and what to do about it.
///
/// `CAVE_JWT_SECRET` is always a way, and the only one that lasts where the
/// system that keeps the files sets their owner or their permissions.
#[derive(Debug, thiserror::Error)]
pub enum Refusal {
    #[error(
        "cannot be read ({0}): start the server as the user it belongs to, name another folder \
         with --data-dir, or set CAVE_JWT_SECRET"
    )]
    Unreadable(#[from] io::Error),
    #[error("is not a file: take it away, and the next start makes one, or set CAVE_JWT_SECRET")]
    NotAFile,
    #[error(
        "belongs to another user (uid {0}), who can sign tokens with it: start the server as \
         that user, name another folder with --data-dir, or set CAVE_JWT_SECRET"
    )]
    OfAnotherUser(u32),
    #[error(
        "is open to other users (mode {0:04o}), and whoever has read it can sign tokens: delete \
         it, and the next start makes a new one, or `chmod 600` it if nobody has. If it is open \
         again after that, something else sets the permissions there: name another folder with \
         --data-dir, or set CAVE_JWT_SECRET"
    )]
    OpenToOthers(u32),
    #[error(
        "is damaged, it should be 64 hexadecimal digits: delete it, and the next start makes a \
         new one, or set CAVE_JWT_SECRET"
    )]
    Damaged,
}

/// The key of this process: the one the program has chosen, or else the value
/// of `CAVE_JWT_SECRET`, for programs and tests that use this crate without
/// [`install`].
pub fn current() -> Result<SigningKey, SigningKeyError> {
    match OF_THIS_PROCESS.get() {
        Some(key) => Ok(key.clone()),
        None => from_environment()?.ok_or(SigningKeyError::NotSet),
    }
}

/// Makes `key` the key of this process.
///
/// # Panics
///
/// If the process has one already: what is signed with one key and checked
/// with another is refused.
pub fn install(key: SigningKey) {
    let first = OF_THIS_PROCESS.set(key).is_ok();
    assert!(first, "this process has a signing key already");
}

/// The key of the process that runs the unit tests of this crate: the one from
/// the environment, or else a fixed one.
#[cfg(test)]
pub(crate) fn for_unit_tests() -> SigningKey {
    static CHOSEN: std::sync::Once = std::sync::Once::new();
    CHOSEN.call_once(|| {
        let given = from_environment().expect("text");
        install(given.unwrap_or_else(|| SigningKey("only-for-the-unit-tests".into())));
    });
    current().expect("it has been chosen")
}

fn from_environment() -> Result<Option<SigningKey>, SigningKeyError> {
    match std::env::var("CAVE_JWT_SECRET") {
        Ok(secret) => Ok(Some(SigningKey(secret))),
        Err(VarError::NotPresent) => Ok(None),
        // The error has the value in it.
        Err(VarError::NotUnicode(_)) => Err(SigningKeyError::NotText),
    }
}

#[cfg(unix)]
pub use file::{in_folder, load};

#[cfg(unix)]
mod file {
    use super::{LEAST_BYTES, Origin, Refusal, SigningKey, SigningKeyError, from_environment};
    use crate::private_file::{self, Exposed};
    use cave_core::data_dir;
    use rand::{RngCore, rngs::OsRng};
    use std::fs::{self, File};
    use std::io::{self, ErrorKind, Read};
    use std::path::Path;

    /// The key for a program that starts, whose data folder is `folder`.
    ///
    /// Unlike [`current`](super::current) it does not take a value of
    /// `CAVE_JWT_SECRET` that is too short.
    pub fn load(folder: Option<&Path>) -> Result<(SigningKey, Origin), SigningKeyError> {
        if let Some(key) = from_environment()? {
            let bytes = key.0.len();
            if bytes < LEAST_BYTES {
                return Err(SigningKeyError::TooShort(bytes));
            }
            return Ok((key, Origin::Environment));
        }
        let folder = folder.ok_or(SigningKeyError::NoFolder)?;
        let (key, new) = in_folder(folder)?;
        let file = folder.join(data_dir::SIGNING_KEY);
        let origin = if new { Origin::NewFile } else { Origin::File };
        Ok((key, origin(file)))
    }

    /// The key in `folder`, and whether it is a new one, because there was
    /// none. A file that is there is never written to.
    ///
    /// A new key is read back: no start goes on with one that the next start
    /// would refuse.
    pub fn in_folder(folder: &Path) -> Result<(SigningKey, bool), SigningKeyError> {
        let file = folder.join(data_dir::SIGNING_KEY);
        let not_made = |reason| SigningKeyError::NotMade {
            file: file.clone(),
            reason,
        };
        // A link that leads nowhere is something that is there.
        let there = fs::symlink_metadata(&file);
        let missing = there.is_err_and(|e| e.kind() == ErrorKind::NotFound);
        if missing {
            private_file::make_folder(folder).map_err(not_made)?;
        }
        // An error here is one that reading the file shows as well.
        if let Ok(Some(owner)) = private_file::stranger_who_has(folder) {
            let folder = folder.to_owned();
            return Err(SigningKeyError::FolderOfAnotherUser { folder, owner });
        }
        let new = missing
            && match make(&file) {
                Ok(()) => true,
                // Another start was faster, and its key is the one.
                Err(e) if e.kind() == ErrorKind::AlreadyExists => false,
                Err(reason) => return Err(not_made(reason)),
            };
        match read(&file) {
            Ok(key) => Ok((key, new)),
            Err(reason) => Err(SigningKeyError::Refused { file, reason }),
        }
    }

    fn make(file: &Path) -> io::Result<()> {
        let mut bytes = [0; LEAST_BYTES];
        OsRng.try_fill_bytes(&mut bytes).map_err(io::Error::other)?;
        private_file::create(file, &format!("{}\n", hex::encode(bytes)))
    }

    fn read(file: &Path) -> Result<SigningKey, Refusal> {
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
        Ok(SigningKey(digits.iter().copied().map(char::from).collect()))
    }
}
