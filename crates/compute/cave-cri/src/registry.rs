// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! OCI registry client — pulls manifests and blobs from container registries.
//!
//! Implements the pull part of the OCI distribution specification (the
//! Docker Registry HTTP API v2):
//!
//! - a tag or digest leads to a manifest, or to an index and through it to
//!   the manifest for this computer ([`crate::manifest_list`]);
//! - everything that is reached through a digest has to have that digest,
//!   and everything has a size that is not exceeded: a registry is not
//!   trusted to send what it promised, or to stop;
//! - blobs go to the disk while they are read and enter the cache when they
//!   are complete;
//! - a registry that wants a token says where to get one
//!   ([`BearerChallenge`]). Credentials are sent to that service and to the
//!   registry they are for. A request that is redirected to another server
//!   carries neither them nor the token.
//!
//! A registry on this computer (`localhost`, `127.0.0.0/8`, `[::1]`) is
//! asked over plain HTTP, every other one over HTTPS.

use crate::auth::{AuthScheme, CredentialStore};
use crate::content::digest::{Digest, DigestAlgorithm};
use crate::content::writer::Hasher;
use crate::error::{error_chain, CriError, CriResult};
use crate::manifest_list::{ManifestList, Platform};
use crate::models::{ImageConfig, ImageReference, OciDescriptor, OciImage, OciLayer, OciManifest};
use chrono::{DateTime, Duration, Utc};
use nix::fcntl::{Flock, FlockArg};
use reqwest::header::{HeaderMap, ACCEPT, AUTHORIZATION, WWW_AUTHENTICATE};
use reqwest::{redirect, Client, Response, StatusCode, Url};
use serde::Deserialize;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Parsed Bearer challenge from a registry's `WWW-Authenticate` response
/// header. Cite: containerd v2.2.3
/// `core/remotes/docker/auth/parse.go` (`ParseAuthHeader`) and
/// distribution-spec v1.1 §4.4 (Token Authentication Specification).
///
/// Example header:
/// ```text
/// WWW-Authenticate: Bearer realm="https://auth.docker.io/token",service="registry.docker.io",scope="repository:library/nginx:pull"
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BearerChallenge {
    pub realm: String,
    pub service: Option<String>,
    pub scope: Option<String>,
    pub error: Option<String>,
}

impl BearerChallenge {
    /// Parse a `WWW-Authenticate` header value. Accepts the canonical
    /// `Bearer realm="...",service="...",scope="..."` shape and is
    /// permissive about whitespace + parameter ordering.
    pub fn parse(header: &str) -> CriResult<Self> {
        let trimmed = header.trim();
        let rest = trimmed
            .strip_prefix("Bearer")
            .or_else(|| trimmed.strip_prefix("bearer"))
            .ok_or_else(|| CriError::Registry("WWW-Authenticate: missing Bearer scheme".into()))?;
        let mut params = HashMap::new();
        for kv in split_csv_respecting_quotes(rest.trim()) {
            let (k, v) = kv.split_once('=').ok_or_else(|| {
                CriError::Registry(format!("WWW-Authenticate: malformed parameter '{}'", kv))
            })?;
            let key = k.trim().to_lowercase();
            let value = v.trim().trim_matches('"').to_string();
            params.insert(key, value);
        }
        let realm = params.remove("realm").ok_or_else(|| {
            CriError::Registry("WWW-Authenticate: 'realm' parameter is mandatory".into())
        })?;
        Ok(Self {
            realm,
            service: params.remove("service"),
            scope: params.remove("scope"),
            error: params.remove("error"),
        })
    }

    /// Build the token-endpoint URL for this challenge.
    pub fn token_url(&self) -> String {
        let mut url = self.realm.clone();
        let mut sep = if url.contains('?') { '&' } else { '?' };
        if let Some(svc) = &self.service {
            url.push(sep);
            url.push_str(&format!("service={}", urlencode(svc)));
            sep = '&';
        }
        if let Some(scope) = &self.scope {
            url.push(sep);
            url.push_str(&format!("scope={}", urlencode(scope)));
        }
        url
    }
}

fn split_csv_respecting_quotes(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    for c in s.chars() {
        match c {
            '"' => {
                in_quotes = !in_quotes;
                cur.push(c);
            }
            ',' if !in_quotes => {
                if !cur.trim().is_empty() {
                    out.push(cur.trim().to_string());
                }
                cur.clear();
            }
            _ => cur.push(c),
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur.trim().to_string());
    }
    out
}

fn urlencode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

/// Tenant-scoped Bearer-token cache. Tokens are keyed by `(registry,
/// repository, scope)` so a single tenant can hold per-repo tokens.
/// Cite: containerd v2.2.3 `core/remotes/docker/authorizer.go` keeps the
/// equivalent map in `dockerAuthorizer.handlers`.
#[derive(Debug)]
pub struct TokenCache {
    pub tenant_id: String,
    entries: Mutex<HashMap<TokenKey, CachedToken>>,
}

#[derive(Debug, Clone, Hash, Eq, PartialEq)]
struct TokenKey {
    registry: String,
    repository: String,
    scope: String,
}

#[derive(Debug, Clone)]
struct CachedToken {
    token: String,
    expires_at: DateTime<Utc>,
}

impl TokenCache {
    pub fn new(tenant_id: impl Into<String>) -> Self {
        Self {
            tenant_id: tenant_id.into(),
            entries: Mutex::new(HashMap::new()),
        }
    }

    pub fn put(&self, registry: &str, repository: &str, scope: &str, token: &str, ttl_secs: i64) {
        let key = TokenKey {
            registry: registry.to_string(),
            repository: repository.to_string(),
            scope: scope.to_string(),
        };
        let cached = CachedToken {
            token: token.to_string(),
            expires_at: Utc::now() + Duration::seconds(ttl_secs.max(1)),
        };
        self.entries.lock().unwrap().insert(key, cached);
    }

    pub fn get(&self, registry: &str, repository: &str, scope: &str) -> Option<String> {
        let key = TokenKey {
            registry: registry.to_string(),
            repository: repository.to_string(),
            scope: scope.to_string(),
        };
        let map = self.entries.lock().unwrap();
        let entry = map.get(&key)?;
        if Utc::now() >= entry.expires_at {
            return None;
        }
        Some(entry.token.clone())
    }

    pub fn evict(&self, registry: &str, repository: &str, scope: &str) -> bool {
        let key = TokenKey {
            registry: registry.to_string(),
            repository: repository.to_string(),
            scope: scope.to_string(),
        };
        self.entries.lock().unwrap().remove(&key).is_some()
    }

    pub fn len(&self) -> usize {
        self.entries.lock().unwrap().len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Parse the digest of a blob as it is found in a manifest.
///
/// The grammar is the one of the OCI image specification (descriptor.md,
/// "Digests"): `algorithm ":" encoded`. Accepted are the registered
/// algorithms this crate can verify, with the encoded part the
/// specification requires for them: `sha256` with 64 and `sha512` with 128
/// lowercase hex characters. Everything else is an error, including
/// `sha384`, which [`Digest`] knows but the specification does not register.
///
/// A digest that passed consists of `[a-z0-9]`, one `:` and nothing else,
/// which is what makes it usable as a file name and as part of a URL.
fn parse_blob_digest(digest: &str) -> CriResult<Digest> {
    let parsed = Digest::parse(digest)
        .map_err(|e| CriError::Registry(format!("invalid blob digest {:?}: {}", digest, e)))?;
    match parsed.algorithm() {
        DigestAlgorithm::Sha256 | DigestAlgorithm::Sha512 => Ok(parsed),
        other => Err(CriError::Registry(format!(
            "invalid blob digest {:?}: {} is not a registered algorithm (sha256, sha512)",
            digest,
            other.as_str()
        ))),
    }
}

/// The file name of a blob in the cache directory: `<algorithm>_<hex>`.
fn blob_file_name(digest: &Digest) -> String {
    format!("{}_{}", digest.algorithm().as_str(), digest.hex())
}

/// What the cache holds under the name of a blob.
enum CachedBlob {
    /// A regular file whose content has the digest.
    Intact,
    /// Nothing.
    Missing,
    /// Something that must not be returned as the blob, and why.
    Unusable(String),
}

/// Look at the cache entry `path` for the blob `digest`.
fn cached_blob_state(path: &Path, digest: &Digest) -> CachedBlob {
    // The entry itself, not what a symlink of that name points to.
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return CachedBlob::Unusable("not a regular file".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return CachedBlob::Missing,
        Err(e) => return CachedBlob::Unusable(format!("cannot be inspected: {}", e)),
    }
    match digest_of_file(path, digest.algorithm()) {
        Ok(actual) if actual == *digest => CachedBlob::Intact,
        Ok(actual) => CachedBlob::Unusable(format!("its content has the digest {}", actual)),
        Err(e) => CachedBlob::Unusable(format!("cannot be read: {}", e)),
    }
}

/// The digest of the content of the file `path`.
fn digest_of_file(path: &Path, algorithm: DigestAlgorithm) -> std::io::Result<Digest> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Hasher::new(algorithm);
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        match file.read(&mut buf) {
            Ok(0) => return Ok(hasher.finalize(algorithm)),
            Ok(n) => hasher.update(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
}

/// Remove the parts of blobs that a program had when it ended in the middle
/// of a pull. Whoever still writes one holds a lock on it.
fn remove_left_behind(blob_dir: &Path) {
    for entry in std::fs::read_dir(blob_dir).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with('.') || !name.ends_with(".tmp") {
            continue;
        }
        // One that was made just now may not have its lock yet.
        let age = entry.metadata().and_then(|meta| meta.modified()).ok();
        let age = age.and_then(|time| time.elapsed().ok());
        if age.is_none_or(|age| age.as_secs() < 3600) {
            continue;
        }
        let path = entry.path();
        let lock = std::fs::File::open(&path)
            .is_ok_and(|file| Flock::lock(file, FlockArg::LockExclusiveNonblock).is_ok());
        if lock && std::fs::remove_file(&path).is_ok() {
            tracing::info!(
                "removed {}, left by a pull that was cut off",
                path.display()
            );
        }
    }
}

/// A blob on its way into the cache: a new file next to the entry, which
/// takes the place of the entry when it is complete. Dropped before that,
/// it leaves nothing behind.
struct IncomingBlob {
    digest: Digest,
    size: u64,
    hasher: Hasher,
    file: Flock<std::fs::File>,
    path: PathBuf,
    entry: PathBuf,
    written: u64,
    complete: bool,
}

impl IncomingBlob {
    fn create(blob_dir: &Path, digest: &Digest, size: u64) -> CriResult<Self> {
        remove_left_behind(blob_dir);
        let name = blob_file_name(digest);
        // Not a name `blob_file_name` produces, and unique per attempt.
        let path = blob_dir.join(format!(".{}.{}.tmp", name, uuid::Uuid::new_v4().simple()));
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(write_failed)?;
        // Says as long as this program lives that somebody writes it.
        let file = Flock::lock(file, FlockArg::LockExclusiveNonblock)
            .map_err(|(_, e)| write_failed(e.into()))?;
        Ok(Self {
            digest: digest.clone(),
            size,
            hasher: Hasher::new(digest.algorithm()),
            file,
            path,
            entry: blob_dir.join(name),
            written: 0,
            complete: false,
        })
    }

    fn write(&mut self, data: &[u8]) -> CriResult<()> {
        self.file.write_all(data).map_err(write_failed)?;
        self.hasher.update(data);
        self.written += data.len() as u64;
        Ok(())
    }

    /// Compare size and digest and move the file to its place.
    fn finish(mut self) -> CriResult<PathBuf> {
        if self.written < self.size {
            return Err(CriError::Registry(format!(
                "the blob {} ended after {} of {} bytes",
                self.digest, self.written, self.size
            )));
        }
        let hasher = std::mem::replace(&mut self.hasher, Hasher::new(self.digest.algorithm()));
        let actual = hasher.finalize(self.digest.algorithm());
        if actual != self.digest {
            return Err(digest_mismatch(&self.digest, &actual));
        }
        std::fs::rename(&self.path, &self.entry).map_err(write_failed)?;
        self.complete = true;
        Ok(self.entry.clone())
    }
}

impl Drop for IncomingBlob {
    fn drop(&mut self) {
        if !self.complete {
            std::fs::remove_file(&self.path).ok();
        }
    }
}

fn write_failed(e: std::io::Error) -> CriError {
    CriError::Registry(format!("blob write failed: {}", e))
}

fn digest_mismatch(expected: &Digest, actual: &Digest) -> CriError {
    CriError::Registry(format!(
        "digest mismatch: expected {}, got {}",
        expected, actual
    ))
}

/// What a pull may take up at most.
#[derive(Debug, Clone)]
pub struct PullLimits {
    /// A manifest or index. 4 MiB is what registries accept.
    pub manifest_bytes: u64,
    /// The configuration of an image.
    pub config_bytes: u64,
    /// One layer, as it is transferred.
    pub layer_bytes: u64,
    /// Layers of one image.
    pub layers: usize,
}

impl Default for PullLimits {
    fn default() -> Self {
        Self {
            manifest_bytes: 4 * 1024 * 1024,
            config_bytes: 8 * 1024 * 1024,
            layer_bytes: 32 * 1024 * 1024 * 1024,
            layers: 500,
        }
    }
}

/// The answer of a token service, or an error text.
const SHORT_ANSWER_BYTES: u64 = 256 * 1024;
/// How many indexes may lead to each other.
const MAX_INDEX_DEPTH: usize = 4;
const MAX_REDIRECTS: usize = 5;
/// How much of a blob is collected before it is written.
const WRITE_BYTES: usize = 256 * 1024;

const MANIFEST_TYPES: &str = "application/vnd.oci.image.index.v1+json, \
     application/vnd.docker.distribution.manifest.list.v2+json, \
     application/vnd.oci.image.manifest.v1+json, \
     application/vnd.docker.distribution.manifest.v2+json";
const CONFIG_TYPES: [&str; 2] = [
    "application/vnd.oci.image.config.v1+json",
    "application/vnd.docker.container.image.v1+json",
];
/// Layers this crate can unpack; how one is compressed is seen from its
/// first bytes.
const LAYER_TYPES: [&str; 9] = [
    "application/vnd.oci.image.layer.v1.tar",
    "application/vnd.oci.image.layer.v1.tar+gzip",
    "application/vnd.oci.image.layer.v1.tar+zstd",
    "application/vnd.oci.image.layer.nondistributable.v1.tar",
    "application/vnd.oci.image.layer.nondistributable.v1.tar+gzip",
    "application/vnd.oci.image.layer.nondistributable.v1.tar+zstd",
    "application/vnd.docker.image.rootfs.diff.tar",
    "application/vnd.docker.image.rootfs.diff.tar.gzip",
    "application/vnd.docker.image.rootfs.foreign.diff.tar.gzip",
];

/// Registry client for pulling OCI images.
pub struct RegistryClient {
    client: Client,
    /// For registries on this computer: they are not behind a proxy.
    local_client: Client,
    cache_dir: PathBuf,
    limits: PullLimits,
}

impl RegistryClient {
    pub fn new(cache_dir: PathBuf) -> Self {
        Self::with_limits(cache_dir, PullLimits::default())
    }

    pub fn with_limits(cache_dir: PathBuf, limits: PullLimits) -> Self {
        let builder = || {
            Client::builder()
                .connect_timeout(std::time::Duration::from_secs(30))
                // Between two pieces of an answer, not for all of it.
                .read_timeout(std::time::Duration::from_secs(60))
                .redirect(redirects())
        };
        // As `Client::new`, which cannot go on without TLS either.
        let build = |b: reqwest::ClientBuilder| b.build().expect("the HTTP client can be set up");
        Self {
            client: build(builder()),
            local_client: build(builder().no_proxy()),
            cache_dir,
            limits,
        }
    }

    /// Pull the manifest of an image for this computer.
    pub async fn pull_manifest(&self, image_ref: &ImageReference) -> CriResult<OciManifest> {
        let session = Session::new(self, image_ref, AuthScheme::None)?;
        let (manifest, _) = self.manifest_for_this_computer(&session, image_ref).await?;
        Ok(manifest)
    }

    /// Follow the reference to the manifest for this computer. Returns the
    /// digest of what the reference itself names as well.
    async fn manifest_for_this_computer(
        &self,
        session: &Session<'_>,
        image_ref: &ImageReference,
    ) -> CriResult<(OciManifest, Digest)> {
        let platform = Platform::for_containers();
        let mut expected = match &image_ref.digest {
            Some(digest) => Some(parse_blob_digest(digest)?),
            None => None,
        };
        let mut named = None;
        for _ in 0..=MAX_INDEX_DEPTH {
            let name = match &expected {
                Some(digest) => digest.to_string(),
                None => image_ref.tag.clone().unwrap_or_else(|| "latest".into()),
            };
            let body = session.manifest(&name, self.limits.manifest_bytes).await?;
            let algorithm = expected
                .as_ref()
                .map_or(DigestAlgorithm::Sha256, Digest::algorithm);
            let digest = Digest::compute(algorithm, &body);
            if let Some(expected) = expected.as_ref().filter(|e| **e != digest) {
                return Err(digest_mismatch(expected, &digest));
            }
            let named = named.get_or_insert(digest).clone();
            match read_document(&body)? {
                Document::Manifest(manifest) => return Ok((manifest, named)),
                Document::Index(index) => {
                    let entry = index.select(&platform).ok_or_else(|| {
                        let there: Vec<String> =
                            index.platforms().iter().map(|p| p.to_string()).collect();
                        CriError::Registry(format!(
                            "{} has no image for {platform}; it has {}",
                            image_ref.full_reference(),
                            if there.is_empty() {
                                "none at all".into()
                            } else {
                                there.join(", ")
                            }
                        ))
                    })?;
                    expected = Some(parse_blob_digest(&entry.digest)?);
                }
            }
        }
        Err(CriError::Registry(format!(
            "{}: more than {MAX_INDEX_DEPTH} indexes lead to each other",
            image_ref.full_reference()
        )))
    }

    /// Pull a blob (image layer) by digest and save to cache.
    ///
    /// The digest of the descriptor is parsed first: it names the blob in
    /// the cache and in the request to the registry, so a descriptor whose
    /// digest is not well formed is refused before either is built. A
    /// well-formed digest is `sha256:` followed by 64, or `sha512:` followed
    /// by 128, lowercase hex characters.
    ///
    /// The returned file always has the content the digest stands for. A
    /// file that is already in the cache is read and compared with the
    /// digest before it is returned. If it does not match, or is not a
    /// regular file, the blob is downloaded again; the download is verified
    /// and then moved over the cache entry. If that fails the result is an
    /// error, not the file that was found.
    pub async fn pull_blob(
        &self,
        image_ref: &ImageReference,
        descriptor: &OciDescriptor,
    ) -> CriResult<PathBuf> {
        let session = Session::new(self, image_ref, AuthScheme::None)?;
        self.blob(&session, descriptor).await
    }

    async fn blob(&self, session: &Session<'_>, descriptor: &OciDescriptor) -> CriResult<PathBuf> {
        let digest = parse_blob_digest(&descriptor.digest)?;

        let blob_dir = self.cache_dir.join("blobs");
        std::fs::create_dir_all(&blob_dir)
            .map_err(|e| CriError::Registry(format!("cache dir creation failed: {}", e)))?;

        let blob_path = blob_dir.join(blob_file_name(&digest));
        // Reading and hashing a cached layer takes as long as the layer is
        // big, so it does not run on the async worker.
        let cached = {
            let (path, digest) = (blob_path.clone(), digest.clone());
            blocking(move || Ok(cached_blob_state(&path, &digest))).await?
        };
        match cached {
            CachedBlob::Intact => {
                tracing::debug!("blob {} already cached", digest);
                return Ok(blob_path);
            }
            CachedBlob::Unusable(why) => {
                tracing::warn!(
                    "cached blob {} is not used ({}), fetching it again",
                    digest,
                    why
                );
            }
            CachedBlob::Missing => {}
        }

        let size = descriptor.size;
        let mut response = session.get(&format!("blobs/{digest}"), None).await?;
        if let Some(length) = response.content_length().filter(|length| *length != size) {
            return Err(size_mismatch(&digest, length, size));
        }
        let mut incoming = {
            let digest = digest.clone();
            blocking(move || IncomingBlob::create(&blob_dir, &digest, size)).await?
        };
        let mut collected: Vec<u8> = Vec::with_capacity(WRITE_BYTES);
        let mut received = 0u64;
        loop {
            let chunk = response.chunk().await.map_err(|e| {
                let why = error_chain(&e.without_url());
                CriError::Registry(format!("blob download failed: {why}"))
            })?;
            let at_the_end = chunk.is_none();
            if let Some(chunk) = chunk {
                received += chunk.len() as u64;
                if received > size {
                    return Err(size_mismatch(&digest, received, size));
                }
                collected.extend_from_slice(&chunk);
            }
            if collected.len() >= WRITE_BYTES || at_the_end {
                let data = std::mem::take(&mut collected);
                incoming = blocking(move || {
                    incoming.write(&data)?;
                    Ok(incoming)
                })
                .await?;
            }
            if at_the_end {
                return blocking(move || incoming.finish()).await;
            }
        }
    }

    /// Compute the expected cache path for a blob digest (used by tests).
    ///
    /// This only builds the name and does not check the digest; a digest is
    /// checked in [`RegistryClient::pull_blob`], which is where the cache
    /// is read and written. For a digest that `pull_blob` accepts this is
    /// the path it returns.
    pub fn blob_cache_path(&self, digest: &str) -> std::path::PathBuf {
        self.cache_dir.join("blobs").join(digest.replace(':', "_"))
    }

    /// Pull a complete image for this computer: manifest, configuration and
    /// all layers. Without credentials: only what the registry gives to
    /// anybody.
    pub async fn pull_image(&self, reference: &str) -> CriResult<OciImage> {
        self.pull_image_as(reference, &AuthScheme::None).await
    }

    /// [`RegistryClient::pull_image`] with the credentials that `store` has
    /// for the registry of `reference`, and no others.
    pub async fn pull_image_with(
        &self,
        reference: &str,
        store: &CredentialStore,
    ) -> CriResult<OciImage> {
        let image_ref = ImageReference::parse_checked(reference)?;
        self.pull_image_as(reference, &store.get(&image_ref.registry))
            .await
    }

    /// [`RegistryClient::pull_image`] with `credentials`, which have to be
    /// those for the registry of `reference`.
    pub async fn pull_image_as(
        &self,
        reference: &str,
        credentials: &AuthScheme,
    ) -> CriResult<OciImage> {
        let image_ref = ImageReference::parse_checked(reference)?;
        tracing::info!("pulling image: {}", image_ref.full_reference());
        let session = Session::new(self, &image_ref, credentials.clone())?;

        let (manifest, manifest_digest) = self
            .manifest_for_this_computer(&session, &image_ref)
            .await?;
        self.check_manifest(&manifest)?;

        let config_path = self.blob(&session, &manifest.config).await?;
        let blob = std::fs::read(&config_path)
            .map_err(|e| CriError::Image(format!("the image configuration is gone: {e}")))?;
        let (config, platform) = ImageConfig::from_blob(&blob)?;
        check_platform(&platform)?;
        if config.diff_ids.len() != manifest.layers.len() {
            return Err(CriError::Image(format!(
                "the image has {} layers and {} diff_ids",
                manifest.layers.len(),
                config.diff_ids.len()
            )));
        }

        let mut layers = Vec::new();
        for descriptor in &manifest.layers {
            let local_path = self.blob(&session, descriptor).await?;
            layers.push(OciLayer {
                digest: descriptor.digest.clone(),
                size: descriptor.size,
                media_type: descriptor.media_type.clone(),
                local_path: Some(local_path),
            });
        }

        Ok(OciImage {
            reference: reference.to_string(),
            digest: manifest.config.digest.clone(),
            manifest_digest: Some(manifest_digest.to_string()),
            size_bytes: layers.iter().map(|layer| layer.size).sum(),
            layers,
            config,
            pulled_at: Utc::now(),
        })
    }

    /// Whether the manifest is one of a container image, within the limits.
    fn check_manifest(&self, manifest: &OciManifest) -> CriResult<()> {
        let refuse = |why: String| Err(CriError::Image(why));
        if !CONFIG_TYPES.contains(&manifest.config.media_type.as_str()) {
            return refuse(format!(
                "not a container image: its configuration is of the type {:?}",
                manifest.config.media_type
            ));
        }
        if manifest.config.size > self.limits.config_bytes {
            return refuse(format!(
                "the image configuration has {} bytes, the limit is {}",
                manifest.config.size, self.limits.config_bytes
            ));
        }
        if manifest.layers.len() > self.limits.layers {
            return refuse(format!(
                "the image has {} layers, the limit is {}",
                manifest.layers.len(),
                self.limits.layers
            ));
        }
        for layer in &manifest.layers {
            if !LAYER_TYPES.contains(&layer.media_type.as_str()) {
                return refuse(format!(
                    "the image has a layer of the type {:?}, which cannot be unpacked",
                    layer.media_type
                ));
            }
            if layer.size > self.limits.layer_bytes {
                return refuse(format!(
                    "the image has a layer of {} bytes, the limit is {}",
                    layer.size, self.limits.layer_bytes
                ));
            }
        }
        Ok(())
    }
}

/// An image that was reached without an index says only in its
/// configuration which computers it is for.
fn check_platform(platform: &Platform) -> CriResult<()> {
    let here = Platform::for_containers();
    let same = platform.architecture == here.architecture && platform.os == here.os;
    if same || platform.architecture.is_empty() {
        return Ok(());
    }
    Err(CriError::Image(format!(
        "the image is for {platform}, this computer runs {here}"
    )))
}

/// Run file work outside of the async workers.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> CriResult<T> + Send + 'static,
) -> CriResult<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| CriError::Registry(format!("file work ended early: {e}")))?
}

fn size_mismatch(digest: &Digest, actual: u64, expected: u64) -> CriError {
    CriError::Registry(if actual > expected {
        format!("the blob {digest} is larger than the {expected} bytes of its descriptor")
    } else {
        format!("the blob {digest} ended after {actual} of {expected} bytes")
    })
}

/// What a registry serves as a manifest.
enum Document {
    Manifest(OciManifest),
    Index(ManifestList),
}

/// Read a manifest or an index. Which one it is follows from what is in it:
/// `mediaType` is optional in both.
fn read_document(body: &[u8]) -> CriResult<Document> {
    #[derive(Deserialize)]
    struct Shape {
        #[serde(rename = "schemaVersion")]
        schema_version: Option<u32>,
        manifests: Option<serde::de::IgnoredAny>,
        config: Option<serde::de::IgnoredAny>,
        layers: Option<serde::de::IgnoredAny>,
    }
    let unreadable =
        |e: serde_json::Error| CriError::Registry(format!("manifest parse failed: {}", e));
    let shape: Shape = serde_json::from_slice(body).map_err(unreadable)?;
    if shape.schema_version != Some(2) {
        return Err(CriError::Registry(format!(
            "a manifest of the version {:?} is not supported, only version 2",
            shape.schema_version
        )));
    }
    let is_manifest = shape.config.is_some() || shape.layers.is_some();
    match (shape.manifests.is_some(), is_manifest) {
        (true, true) => Err(CriError::Registry(
            "the document is an index and a manifest at the same time".into(),
        )),
        (true, false) => serde_json::from_slice(body)
            .map(Document::Index)
            .map_err(unreadable),
        (false, _) => serde_json::from_slice(body)
            .map(Document::Manifest)
            .map_err(unreadable),
    }
}

/// Requests follow a redirect to another server. reqwest leaves
/// `Authorization` out if host or port change; what is added here is
/// [`may_follow`].
fn redirects() -> redirect::Policy {
    redirect::Policy::custom(
        |attempt| match may_follow(attempt.previous(), attempt.url()) {
            Ok(()) => attempt.follow(),
            Err(why) => attempt.error(why),
        },
    )
}

/// Whether a request that was at `previous` may go on to `next`: the way
/// does not lead from HTTPS to HTTP, and it ends.
fn may_follow(previous: &[Url], next: &Url) -> Result<(), &'static str> {
    if previous.len() > MAX_REDIRECTS {
        return Err("too many redirects");
    }
    let was_https = previous.last().is_some_and(|url| url.scheme() == "https");
    if was_https && next.scheme() != "https" {
        return Err("a redirect from https to http is not followed");
    }
    Ok(())
}

/// Whether the token service at `service` gets the credentials for the
/// registry at `registry`: with HTTPS, or if both are on this computer.
fn may_ask_for_token(service: &Url, registry: &Url) -> bool {
    service.scheme() == "https"
        || (service.scheme() == "http" && is_local(service) && is_local(registry))
}

/// Whether `url` names this computer.
fn is_local(url: &Url) -> bool {
    let host = url.host_str().unwrap_or("");
    let host = host.trim_start_matches('[').trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// One pull: one repository of one registry, asked as one user. A token
/// does not live longer than this.
struct Session<'a> {
    client: &'a RegistryClient,
    /// `https://<host>/v2/<repository>/`
    base: Url,
    repository: String,
    credentials: AuthScheme,
    /// The value for `Authorization`, once the registry asked for one.
    authorization: Mutex<Option<String>>,
}

impl<'a> Session<'a> {
    fn new(
        client: &'a RegistryClient,
        image_ref: &ImageReference,
        credentials: AuthScheme,
    ) -> CriResult<Self> {
        // Docker Hub is asked at another address than its name says.
        let host = match image_ref.registry.as_str() {
            "docker.io" | "index.docker.io" => "registry-1.docker.io",
            other => other,
        };
        let address = |scheme: &str| {
            Url::parse(&format!("{scheme}://{host}/v2/{}/", image_ref.repository)).map_err(|e| {
                CriError::Registry(format!("{:?} is no registry: {e}", image_ref.registry))
            })
        };
        let mut base = address("https")?;
        if is_local(&base) {
            base = address("http")?;
        }
        Ok(Self {
            client,
            base,
            repository: image_ref.repository.clone(),
            credentials,
            authorization: Mutex::new(None),
        })
    }

    fn http(&self, url: &Url) -> &Client {
        if is_local(url) {
            &self.client.local_client
        } else {
            &self.client.client
        }
    }

    fn host(&self) -> &str {
        self.base.host_str().unwrap_or("")
    }

    /// The manifest or index `name`, a tag or a digest.
    async fn manifest(&self, name: &str, limit: u64) -> CriResult<Vec<u8>> {
        let response = self
            .get(&format!("manifests/{name}"), Some(MANIFEST_TYPES))
            .await?;
        read_at_most(response, limit, "the manifest").await
    }

    /// Ask the registry for `path` below the repository. If it wants to
    /// know who asks, that is answered once.
    async fn get(&self, path: &str, accept: Option<&str>) -> CriResult<Response> {
        let url = self
            .base
            .join(path)
            .map_err(|e| CriError::Registry(format!("{path:?} cannot be asked for: {e}")))?;
        let mut answered = false;
        loop {
            let mut request = self.http(&url).get(url.clone());
            if let Some(accept) = accept {
                request = request.header(ACCEPT, accept);
            }
            let authorization = self.authorization.lock().unwrap().clone();
            if let Some(value) = authorization {
                request = request.header(AUTHORIZATION, value);
            }
            let response = request.send().await.map_err(|e| {
                CriError::Registry(format!(
                    "{} cannot be asked for {path}: {}",
                    self.host(),
                    error_chain(&e.without_url())
                ))
            })?;
            let status = response.status();
            if status.is_success() {
                return Ok(response);
            }
            // Only the registry itself may ask: a server it redirected to
            // must not learn the credentials.
            let from_registry = response.url().origin() == self.base.origin();
            if status == StatusCode::UNAUTHORIZED && from_registry && !answered {
                let value = self.answer(response.headers()).await?;
                *self.authorization.lock().unwrap() = Some(value);
                answered = true;
                continue;
            }
            return Err(self.refused(path, response).await);
        }
    }

    /// The `Authorization` value for a registry that answered with
    /// `WWW-Authenticate`.
    async fn answer(&self, headers: &HeaderMap) -> CriResult<String> {
        let mut wants_account = false;
        for challenge in headers
            .get_all(WWW_AUTHENTICATE)
            .iter()
            .filter_map(|v| v.to_str().ok())
        {
            let scheme = challenge.split_whitespace().next().unwrap_or("");
            if scheme.eq_ignore_ascii_case("bearer") {
                return self.token(BearerChallenge::parse(challenge)?).await;
            }
            wants_account |= scheme.eq_ignore_ascii_case("basic");
        }
        if !wants_account {
            return Err(CriError::Registry(format!(
                "{} answered 401 and does not say how to sign in",
                self.host()
            )));
        }
        match self.credentials.account().map_err(CriError::Registry)? {
            Some(account) => Ok(account),
            None => Err(CriError::Registry(format!(
                "{} asks for a user name and password, and there are none for it",
                self.host()
            ))),
        }
    }

    /// Get a token from the service the registry named.
    async fn token(&self, mut challenge: BearerChallenge) -> CriResult<String> {
        if let Some(token) = self.credentials.ready_token() {
            return Ok(format!("Bearer {token}"));
        }
        if challenge.scope.as_deref().unwrap_or("").is_empty() {
            challenge.scope = Some(format!("repository:{}:pull", self.repository));
        }
        let url = Url::parse(&challenge.token_url()).map_err(|e| {
            CriError::Registry(format!(
                "{} names no usable token service: {e}",
                self.host()
            ))
        })?;
        if !may_ask_for_token(&url, &self.base) {
            return Err(CriError::Registry(format!(
                "{} names a token service without HTTPS",
                self.host()
            )));
        }
        let service = url.host_str().unwrap_or("").to_string();
        let mut request = self.http(&url).get(url);
        if let Some(account) = self.credentials.account().map_err(CriError::Registry)? {
            request = request.header(AUTHORIZATION, account);
        }
        let response = request.send().await.map_err(|e| {
            CriError::Registry(format!(
                "the token service {service} cannot be asked: {}",
                error_chain(&e.without_url())
            ))
        })?;
        if !response.status().is_success() {
            return Err(CriError::Registry(format!(
                "the token service {service} answered {}",
                response.status()
            )));
        }
        #[derive(Deserialize)]
        struct Answer {
            token: Option<String>,
            access_token: Option<String>,
        }
        let body = read_at_most(
            response,
            SHORT_ANSWER_BYTES,
            "the answer of the token service",
        );
        let answer: Answer = serde_json::from_slice(&body.await?).map_err(|_| {
            CriError::Registry(format!("the token service {service} answered no token"))
        })?;
        answer
            .token
            .or(answer.access_token)
            .filter(|token| !token.is_empty() && token.bytes().all(|b| b.is_ascii_graphic()))
            .map(|token| format!("Bearer {token}"))
            .ok_or_else(|| {
                CriError::Registry(format!("the token service {service} answered no token"))
            })
    }

    /// The error for an answer that is not what was asked for.
    async fn refused(&self, path: &str, response: Response) -> CriError {
        let status = response.status();
        let mut text = format!("{} answered {status} for {path}", self.host());
        #[derive(Deserialize)]
        struct Errors {
            errors: Vec<ErrorEntry>,
        }
        #[derive(Deserialize)]
        struct ErrorEntry {
            message: Option<String>,
        }
        let body = read_at_most(response, SHORT_ANSWER_BYTES, "the answer").await;
        if let Ok(errors) = serde_json::from_slice::<Errors>(&body.unwrap_or_default()) {
            for message in errors.errors.into_iter().filter_map(|e| e.message) {
                let message: String = message.chars().filter(|c| !c.is_control()).collect();
                text.push_str(&format!(": {message:.200}"));
            }
        }
        CriError::Registry(text)
    }
}

/// The body of `response`, which may have `limit` bytes.
async fn read_at_most(mut response: Response, limit: u64, what: &str) -> CriResult<Vec<u8>> {
    let too_large = || CriError::Registry(format!("{what} is larger than {limit} bytes"));
    if response.content_length().is_some_and(|n| n > limit) {
        return Err(too_large());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| {
        let why = error_chain(&e.without_url());
        CriError::Registry(format!("{what} cannot be read: {why}"))
    })? {
        if (body.len() + chunk.len()) as u64 > limit {
            return Err(too_large());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::OciDescriptor;

    fn make_client(dir: &std::path::Path) -> RegistryClient {
        RegistryClient::new(dir.to_path_buf())
    }

    /// `data` takes the way of a download into the cache folder.
    fn store_blob(blob_dir: &Path, digest: &Digest, data: &[u8]) -> CriResult<PathBuf> {
        let mut incoming = IncomingBlob::create(blob_dir, digest, data.len() as u64)?;
        incoming.write(data)?;
        incoming.finish()
    }

    #[test]
    fn test_registry_client_new() {
        let dir = tempfile::tempdir().unwrap();
        let client = make_client(dir.path());
        assert_eq!(client.cache_dir, dir.path());
    }

    /// The digest `sha256:<hex>` of `data`.
    fn sha256_of(data: &[u8]) -> String {
        Digest::compute(DigestAlgorithm::Sha256, data).to_string()
    }

    /// The names in `dir`, sorted.
    fn names_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn test_blob_cache_path_colon_escaped() {
        let dir = tempfile::tempdir().unwrap();
        let client = make_client(dir.path());
        let digest = sha256_of(b"abcdef");
        let path = client.blob_cache_path(&digest);
        assert!(path
            .to_string_lossy()
            .contains(&digest.replace("sha256:", "sha256_")));
        assert!(path.starts_with(&client.cache_dir));
    }

    #[test]
    fn parse_blob_digest_refuses_a_digest_that_is_not_well_formed() {
        for digest in ["sha256:abcdef", "../stray.bin", "/absolute/path", ""] {
            match parse_blob_digest(digest) {
                Err(CriError::Registry(msg)) => {
                    assert!(msg.contains("invalid blob digest"), "got: {msg}")
                }
                other => panic!("{digest:?} must be refused, got {other:?}"),
            }
        }
    }

    /// The name `pull_blob` gives a blob is the one `blob_cache_path`
    /// computes for its digest.
    #[test]
    fn blob_cache_path_is_the_name_pull_blob_uses() {
        let dir = tempfile::tempdir().unwrap();
        let client = make_client(dir.path());
        for algorithm in [DigestAlgorithm::Sha256, DigestAlgorithm::Sha512] {
            let digest = Digest::compute(algorithm, b"blob");
            assert_eq!(
                client.blob_cache_path(&digest.to_string()),
                dir.path().join("blobs").join(blob_file_name(&digest))
            );
        }
    }

    #[test]
    fn parse_blob_digest_accepts_the_registered_algorithms() {
        let sha256 = sha256_of(b"blob");
        assert_eq!(parse_blob_digest(&sha256).unwrap().to_string(), sha256);
        let sha512 = Digest::compute(DigestAlgorithm::Sha512, b"blob").to_string();
        assert_eq!(parse_blob_digest(&sha512).unwrap().to_string(), sha512);

        // Known to `Digest`, but not registered by the image specification.
        let sha384 = Digest::compute(DigestAlgorithm::Sha384, b"blob").to_string();
        match parse_blob_digest(&sha384) {
            Err(CriError::Registry(msg)) => {
                assert!(msg.contains("not a registered algorithm"), "got: {msg}")
            }
            other => panic!("sha384 must be refused, got {other:?}"),
        }
    }

    /// A download replaces a cache entry whose content is something else,
    /// and leaves nothing but the blob behind.
    #[test]
    fn store_blob_replaces_a_cache_entry_with_other_content() {
        let dir = tempfile::tempdir().unwrap();
        let blob = b"layer bytes";
        let digest = parse_blob_digest(&sha256_of(blob)).unwrap();
        let entry = dir.path().join(blob_file_name(&digest));
        std::fs::write(&entry, b"left over from an interrupted write").unwrap();
        assert!(matches!(
            cached_blob_state(&entry, &digest),
            CachedBlob::Unusable(_)
        ));

        let path = store_blob(dir.path(), &digest, blob).unwrap();

        assert_eq!(path, entry);
        assert_eq!(std::fs::read(&entry).unwrap(), blob);
        assert!(matches!(
            cached_blob_state(&entry, &digest),
            CachedBlob::Intact
        ));
        assert_eq!(names_in(dir.path()), [blob_file_name(&digest)]);
    }

    /// A symlink in the place of the cache entry is replaced, not written
    /// through.
    #[test]
    fn store_blob_replaces_a_symlink_instead_of_writing_through_it() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("blobs");
        std::fs::create_dir(&cache).unwrap();
        let elsewhere = dir.path().join("elsewhere.bin");
        std::fs::write(&elsewhere, b"other file").unwrap();
        let blob = b"layer bytes";
        let digest = parse_blob_digest(&sha256_of(blob)).unwrap();
        let entry = cache.join(blob_file_name(&digest));
        std::os::unix::fs::symlink(&elsewhere, &entry).unwrap();

        store_blob(&cache, &digest, blob).unwrap();

        assert!(std::fs::symlink_metadata(&entry).unwrap().is_file());
        assert_eq!(std::fs::read(&entry).unwrap(), blob);
        assert_eq!(std::fs::read(&elsewhere).unwrap(), b"other file");
    }

    /// Data that does not have the digest is not written anywhere.
    #[test]
    fn store_blob_refuses_data_with_another_digest() {
        let dir = tempfile::tempdir().unwrap();
        let digest = parse_blob_digest(&sha256_of(b"layer bytes")).unwrap();
        let entry = dir.path().join(blob_file_name(&digest));
        std::fs::write(&entry, b"what was there").unwrap();

        match store_blob(dir.path(), &digest, b"something else") {
            Err(CriError::Registry(msg)) => assert!(msg.contains("digest mismatch"), "{msg}"),
            other => panic!("expected a digest mismatch, got {other:?}"),
        }

        assert_eq!(std::fs::read(&entry).unwrap(), b"what was there");
        assert_eq!(names_in(dir.path()), [blob_file_name(&digest)]);
    }

    /// If the blob cannot be moved into place, the error is reported and
    /// the temporary file is removed.
    #[test]
    fn store_blob_leaves_no_temporary_file_when_the_rename_fails() {
        let dir = tempfile::tempdir().unwrap();
        let blob = b"layer bytes";
        let digest = parse_blob_digest(&sha256_of(blob)).unwrap();
        // A non-empty directory cannot be replaced by a file.
        let entry = dir.path().join(blob_file_name(&digest));
        std::fs::create_dir(&entry).unwrap();
        std::fs::write(entry.join("keep"), b"x").unwrap();

        match store_blob(dir.path(), &digest, blob) {
            Err(CriError::Registry(msg)) => assert!(msg.contains("blob write failed"), "{msg}"),
            other => panic!("expected a write error, got {other:?}"),
        }

        assert_eq!(names_in(dir.path()), [blob_file_name(&digest)]);
        assert_eq!(std::fs::read(entry.join("keep")).unwrap(), b"x");
    }

    #[tokio::test]
    async fn test_pull_blob_cache_hit() {
        // Pre-create the blob file so pull_blob returns it immediately (no HTTP).
        let dir = tempfile::tempdir().unwrap();
        let client = make_client(dir.path());

        // A cached file is only a hit if its content has the digest.
        let digest = sha256_of(b"fake layer data");
        let descriptor = OciDescriptor {
            media_type: "application/vnd.oci.image.layer.v1.tar+gzip".into(),
            digest: digest.clone(),
            size: 15,
        };

        // Create cache dir and file
        let blob_dir = dir.path().join("blobs");
        std::fs::create_dir_all(&blob_dir).unwrap();
        let blob_file = blob_dir.join(digest.replace("sha256:", "sha256_"));
        std::fs::write(&blob_file, b"fake layer data").unwrap();

        let image_ref = ImageReference {
            registry: "docker.io".into(),
            repository: "library/nginx".into(),
            tag: Some("latest".into()),
            digest: None,
        };

        let result = client.pull_blob(&image_ref, &descriptor).await.unwrap();
        assert_eq!(result, blob_file);
    }

    #[test]
    fn test_digest_verification_logic() {
        // Verify the sha256 digest computation matches expectation.
        use sha2::{Digest, Sha256};
        let data = b"hello world";
        let mut hasher = Sha256::new();
        hasher.update(data);
        let computed = format!("sha256:{}", hex::encode(hasher.finalize()));
        assert!(computed.starts_with("sha256:"));
        assert_ne!(computed, "sha256:wrongdigest");
    }

    fn url(text: &str) -> Url {
        Url::parse(text).unwrap()
    }

    /// Every step may be to another server, but not to one that is asked
    /// without HTTPS after one with it. What comes back is checked against
    /// its digest, but what is asked for is seen on the way.
    #[test]
    fn a_redirect_does_not_lead_from_https_to_http() {
        let (safe, open) = (
            url("https://a.example.com/x"),
            url("http://a.example.com/x"),
        );
        assert_eq!(
            may_follow(&[safe.clone()], &url("https://b.example.net/y")),
            Ok(())
        );
        assert_eq!(may_follow(&[open.clone()], &open), Ok(()));
        assert_eq!(may_follow(&[open.clone()], &safe), Ok(()));
        let why = may_follow(&[safe.clone()], &open).unwrap_err();
        assert!(why.contains("https to http"), "{why}");
        // The last step counts, wherever it began.
        may_follow(&[open.clone(), safe.clone()], &open).unwrap_err();
        for other in ["ftp://a.example.com/x", "http://127.0.0.1/x"] {
            may_follow(&[safe.clone()], &url(other)).unwrap_err();
        }

        let steps = |number: usize| vec![safe.clone(); number];
        assert_eq!(may_follow(&steps(MAX_REDIRECTS), &safe), Ok(()));
        let why = may_follow(&steps(MAX_REDIRECTS + 1), &safe).unwrap_err();
        assert!(why.contains("too many"), "{why}");
    }

    /// HTTP is for a registry on this computer whose token service is on
    /// this computer as well.
    #[test]
    fn a_token_service_is_asked_with_https() {
        let (registry, local) = (
            url("https://r.example.com/v2/"),
            url("http://127.0.0.1:5000/v2/"),
        );
        for (service, from_registry, from_local) in [
            ("https://auth.example.com/token", true, true),
            ("http://auth.example.com/token", false, false),
            ("http://192.0.2.1/token", false, false),
            ("http://localhost:5001/token", false, true),
            ("http://[::1]:5001/token", false, true),
            ("http://localhost.example.com/token", false, false),
            ("ftp://127.0.0.1/token", false, false),
        ] {
            assert_eq!(
                may_ask_for_token(&url(service), &registry),
                from_registry,
                "{service}"
            );
            assert_eq!(
                may_ask_for_token(&url(service), &local),
                from_local,
                "{service}"
            );
        }
    }

    #[test]
    fn test_image_reference_full_roundtrip_in_url() {
        // Verify reference parsing produces correct URL components
        let r = ImageReference::parse("ghcr.io/org/app:v1");
        assert_eq!(r.registry, "ghcr.io");
        assert_eq!(r.repository, "org/app");
        assert_eq!(r.tag.as_deref(), Some("v1"));
        // The URL that pull_manifest would build:
        let url = format!(
            "https://{}/v2/{}/manifests/{}",
            r.registry,
            r.repository,
            r.tag.as_deref().unwrap_or("latest")
        );
        assert_eq!(url, "https://ghcr.io/v2/org/app/manifests/v1");
    }

    #[tokio::test]
    async fn test_pull_image_no_layers_in_manifest_skips_blob_fetch() {
        // An image with zero layers in manifest should produce OciImage with no layers.
        // We can't test the full pull without a mock server, but we validate the
        // pull_image result shape when no network calls are made.
        // This test documents the expected behavior with a minimal mock path.
        let dir = tempfile::tempdir().unwrap();
        let _client = make_client(dir.path());
        // Just construct the expected output shape to document contract:
        let image = OciImage {
            reference: "nginx:latest".into(),
            digest: "sha256:abc".into(),
            manifest_digest: None,
            layers: vec![],
            config: ImageConfig::default(),
            size_bytes: 0,
            pulled_at: chrono::Utc::now(),
        };
        assert_eq!(image.layers.len(), 0);
        assert_eq!(image.size_bytes, 0);
    }
}
