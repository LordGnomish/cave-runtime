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

use cave_core::secret_key::{self, SecretKeyError};
use hmac::{Hmac, KeyInit, Mac};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use serde::Serialize;
use sha2::Sha256;
use std::env::VarError;
use std::fmt;
use std::io;
use std::path::PathBuf;
use std::sync::OnceLock;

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
        EncodingKey::from_secret(self.0.as_bytes())
            .and_then(|key| encode(&Header::new(Algorithm::HS256), claims, &key))
            .map_err(SigningKeyError::NotSigned)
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
    #[error("there is no signing key: {0}")]
    NoKey(SecretKeyError),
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

/// What [`cave_core::secret_key`] says, with what helps where the server has
/// its signing key.
impl From<SecretKeyError> for SigningKeyError {
    fn from(error: SecretKeyError) -> Self {
        match error {
            SecretKeyError::FolderOfAnotherUser { folder, owner } => {
                Self::FolderOfAnotherUser { folder, owner }
            }
            SecretKeyError::NotMade { file, reason } => Self::NotMade { file, reason },
            SecretKeyError::Refused { file, reason } => Self::Refused {
                file,
                reason: match reason {
                    secret_key::Refusal::Unreadable(e) => Refusal::Unreadable(e),
                    secret_key::Refusal::NotAFile => Refusal::NotAFile,
                    secret_key::Refusal::OfAnotherUser(owner) => Refusal::OfAnotherUser(owner),
                    secret_key::Refusal::OpenToOthers(mode) => Refusal::OpenToOthers(mode),
                    secret_key::Refusal::Damaged => Refusal::Damaged,
                },
            },
            other => Self::NoKey(other),
        }
    }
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

#[cfg(test)]
mod tests {
    use super::SigningKey;

    /// The key of developer mode stays the same with another version of the
    /// program; the value was computed with Python.
    #[test]
    fn the_key_for_developer_mode_stays_the_same() {
        let key = SigningKey("0123456789abcdef".repeat(2));
        assert_eq!(
            key.for_dev_mode().as_str(),
            "2c28e7e97b18ecd0604d52dd9dd641a6eddfd319028b8ce8a3e331cc8d2af943"
        );
    }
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
    use super::{Origin, SigningKey, SigningKeyError, from_environment};
    use cave_core::data_dir;
    use cave_core::secret_key::{self, LEAST_BYTES};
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
    /// none, see [`secret_key::in_file`].
    pub fn in_folder(folder: &Path) -> Result<(SigningKey, bool), SigningKeyError> {
        let (key, new) = secret_key::in_file(&folder.join(data_dir::SIGNING_KEY))?;
        Ok((SigningKey(key.as_str().to_owned()), new))
    }
}
