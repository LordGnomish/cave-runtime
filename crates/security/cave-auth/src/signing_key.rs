// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The key the server signs its own tokens with, and checks them with.
//!
//! They are HS256 tokens, so whoever has the key can make one for anybody and
//! with any role. A process has one key, and [`current`] is where everything
//! that signs or checks a token gets it from.
//!
//! The program chooses it when it starts ([`load`], [`install`]): the value of
//! `CAVE_JWT_SECRET`, or else the key in its data folder, which the first
//! start makes.

use crate::jwt_middleware::JwtClaims;
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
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
    pub fn sign(&self, claims: &JwtClaims) -> Result<String, SigningKeyError> {
        let key = EncodingKey::from_secret(self.0.as_bytes());
        encode(&Header::new(Algorithm::HS256), claims, &key).map_err(SigningKeyError::NotSigned)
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
    #[error("CAVE_JWT_SECRET is not text in UTF-8")]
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
    #[error("cannot make the signing key {}: {reason}", .file.display())]
    NotMade { file: PathBuf, reason: io::Error },
    #[error("the signing key {} {reason}", .file.display())]
    Refused { file: PathBuf, reason: Refusal },
    #[error("cannot sign a token: {0}")]
    NotSigned(jsonwebtoken::errors::Error),
}

/// What is wrong with a file that should have the key.
#[derive(Debug, thiserror::Error)]
pub enum Refusal {
    #[error("cannot be read: {0}")]
    Unreadable(#[from] io::Error),
    #[error("is not a file")]
    NotAFile,
    #[error(
        "belongs to another user (uid {0}), who can sign tokens with it: start the server as \
         that user, or name another folder with --data-dir"
    )]
    OfAnotherUser(u32),
    #[error(
        "is open to other users (mode {0:04o}), and whoever has read it can sign tokens: delete \
         it, and the next start makes a new one, or `chmod 600` it if nobody has"
    )]
    OpenToOthers(u32),
    #[error(
        "is damaged, it should be 64 hexadecimal digits: delete it, and the next start makes a \
         new one"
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
    use crate::private_file;
    use cave_core::data_dir;
    use nix::unistd::Uid;
    use rand::{RngCore, rngs::OsRng};
    use std::fs::{self, File};
    use std::io::{self, ErrorKind, Read};
    use std::os::unix::fs::MetadataExt;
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
    pub fn in_folder(folder: &Path) -> Result<(SigningKey, bool), SigningKeyError> {
        let file = folder.join(data_dir::SIGNING_KEY);
        // A link that leads nowhere is something that is there.
        let there = fs::symlink_metadata(&file);
        if there.is_err_and(|e| e.kind() == ErrorKind::NotFound) {
            match make(folder, &file) {
                Ok(key) => return Ok((key, true)),
                // Another start was faster, and its key is the one.
                Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
                Err(reason) => return Err(SigningKeyError::NotMade { file, reason }),
            }
        }
        match read(&file) {
            Ok(key) => Ok((key, false)),
            Err(reason) => Err(SigningKeyError::Refused { file, reason }),
        }
    }

    fn make(folder: &Path, file: &Path) -> io::Result<SigningKey> {
        let mut bytes = [0; LEAST_BYTES];
        OsRng.try_fill_bytes(&mut bytes).map_err(io::Error::other)?;
        let key = SigningKey(hex::encode(bytes));
        private_file::make_folder(folder)?;
        private_file::create(file, &format!("{}\n", key.0))?;
        Ok(key)
    }

    fn read(file: &Path) -> Result<SigningKey, Refusal> {
        // Asked before it is opened, because a pipe would keep the start
        // waiting.
        if !fs::metadata(file)?.is_file() {
            return Err(Refusal::NotAFile);
        }
        let opened = File::open(file)?;
        let about = opened.metadata()?;
        if about.uid() != Uid::effective().as_raw() {
            return Err(Refusal::OfAnotherUser(about.uid()));
        }
        let mode = about.mode() & 0o7777;
        if mode & 0o077 != 0 {
            return Err(Refusal::OpenToOthers(mode));
        }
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
