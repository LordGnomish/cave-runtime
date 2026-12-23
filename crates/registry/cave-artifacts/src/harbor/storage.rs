// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
// Source: goharbor/harbor@c80058d52f555c9bd4552ea14c9d3e73ba0e4b12 src/pkg/blob/manager.go + src/pkg/blob/storage.go
//! Content-addressable registry storage for the life of the process. The layers
//! that clients push are in files, everything else is in memory.
//!
//! Production deployments would back this with S3/GCS/Azure Blob, but the
//! interface is the same — only the Store impl changes.

use crate::harbor::models::{Descriptor, ManifestEntry};
use axum::body::Body;
use bytes::Bytes;
use chrono::Utc;
use futures::{Stream, StreamExt, stream};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::io::{ErrorKind, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tempfile::{NamedTempFile, TempPath};
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::{Mutex, RwLock};
use tokio_util::io::ReaderStream;
use tracing::debug;
use uuid::Uuid;

// ── Storage structs ───────────────────────────────────────────────────────────

/// Index of all manifests across all repos.
#[derive(Default)]
struct ManifestIndex {
    /// (repo, digest) → ManifestEntry
    by_digest: HashMap<(String, String), ManifestEntry>,
    /// (repo, tag) → digest
    by_tag: HashMap<(String, String), String>,
    /// subject_digest → Vec<manifest_digest> (OCI 1.1 referrers)
    referrers: HashMap<String, Vec<String>>,
    /// known repositories
    repos: HashSet<String>,
}

/// The longest layer, in bytes: 10 GiB.
pub const LARGEST_LAYER: u64 = 10 << 30;

/// The content of a blob: what the server has fetched or made itself is in
/// memory, and what a client has pushed in a file.
#[derive(Clone)]
enum Blob {
    Memory(Bytes),
    File(Arc<LayerFile>),
}

/// A file that is deleted with the last reference to it.
struct LayerFile {
    path: TempPath,
    length: u64,
}

/// A blob that is there to be read: in memory, or a file and its length.
enum Opened {
    Memory(Bytes),
    File(File, u64),
}

/// A layer that is coming in.
struct Upload {
    repository: String,
    /// There is none before the first part.
    file: Option<(File, TempPath)>,
    /// Of what is in the file.
    hash: Sha256,
    length: u64,
}

/// An upload; `None` if it has ended.
type Slot = Arc<Mutex<Option<Upload>>>;

/// Why a part of a layer is not taken. The upload is as it was before it, and
/// has ended if the file cannot be written.
#[derive(Debug, thiserror::Error)]
pub enum UploadError {
    #[error("upload session not found")]
    Unknown,
    #[error("the layer is longer than {0} bytes")]
    TooLong(u64),
    #[error("the body broke off")]
    BrokenOff,
    #[error("digest mismatch")]
    Digest,
    #[error("the layer cannot be stored: {0}")]
    Storage(#[from] std::io::Error),
}

impl Upload {
    /// Writes `body` to the end of the file.
    async fn append<E>(
        &mut self,
        file: &mut File,
        mut body: impl Stream<Item = Result<Bytes, E>> + Unpin,
        longest: u64,
    ) -> Result<(), UploadError> {
        while let Some(piece) = body.next().await {
            let piece = piece.map_err(|_| UploadError::BrokenOff)?;
            self.length += piece.len() as u64;
            if self.length > longest {
                return Err(UploadError::TooLong(longest));
            }
            self.hash.update(&piece);
            file.write_all(&piece).await?;
        }
        Ok(file.flush().await?)
    }

    /// The same, or nothing of it.
    async fn append_all<E>(
        &mut self,
        body: impl Stream<Item = Result<Bytes, E>> + Unpin,
        folder: &Path,
        longest: u64,
    ) -> Result<(), UploadError> {
        let (mut file, path) = match self.file.take() {
            Some(file) => file,
            None => {
                let (file, path) = new_file(folder)?.into_parts();
                (File::from_std(file), path)
            }
        };
        let (hash, length) = (self.hash.clone(), self.length);
        let result = self.append(&mut file, body, longest).await;
        if result.is_err() {
            (self.hash, self.length) = (hash, length);
            // What is still on its way to the file has to arrive first.
            let _ = file.flush().await;
            file.set_len(length).await?;
            file.seek(SeekFrom::Start(length)).await?;
        }
        self.file = Some((file, path));
        result
    }
}

/// A file for a layer in `folder`. The folder is made again if it is gone: a
/// program that cleans up can have taken it.
fn new_file(folder: &Path) -> std::io::Result<NamedTempFile> {
    let mut file = tempfile::Builder::new();
    let file = file.prefix("cave-layer-");
    match file.tempfile_in(folder) {
        Err(e) if e.kind() == ErrorKind::NotFound => {
            cave_core::private_file::make_folder(folder)?;
            file.tempfile_in(folder)
        }
        result => result,
    }
}

/// Thread-safe, content-addressable registry storage. It is there as long as
/// the process.
pub struct RegistryStorage {
    /// For the files of the layers.
    folder: PathBuf,
    longest: u64,
    blobs: RwLock<HashMap<String, Blob>>,
    blob_refs: RwLock<HashMap<String, HashSet<String>>>,
    manifests: RwLock<ManifestIndex>,
    /// With the repository each was begun in.
    uploads: RwLock<HashMap<String, (String, Slot)>>,
    aliases: RwLock<HashMap<String, String>>,
}

/// Layers of up to 10 GiB, in the folder for temporary files (`TMPDIR`).
impl Default for RegistryStorage {
    fn default() -> Self {
        Self::new(std::env::temp_dir(), LARGEST_LAYER)
    }
}

impl RegistryStorage {
    /// An empty storage that has its files in `folder` and takes no layer that
    /// is longer than `longest` bytes.
    pub fn new(folder: PathBuf, longest: u64) -> Self {
        Self {
            folder,
            longest,
            blobs: RwLock::new(HashMap::new()),
            blob_refs: RwLock::new(HashMap::new()),
            manifests: RwLock::new(ManifestIndex::default()),
            uploads: RwLock::new(HashMap::new()),
            aliases: RwLock::new(HashMap::new()),
        }
    }
}

impl RegistryStorage {
    pub async fn get_blob_by_alias(&self, alias: &str) -> Option<Bytes> {
        let digest = self.aliases.read().await.get(alias).cloned()?;
        self.get_blob(&digest).await
    }

    pub async fn put_blob_with_alias(&self, alias: String, data: Bytes) {
        let digest = compute_digest(&data);
        self.blobs
            .write()
            .await
            .insert(digest.clone(), Blob::Memory(data));
        self.aliases.write().await.insert(alias, digest);
    }
}

// ── Digest helpers ────────────────────────────────────────────────────────────

pub fn compute_digest(data: &[u8]) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(data)))
}

pub fn verify_digest(data: &[u8], expected: &str) -> bool {
    let expected = expected.strip_prefix("sha256:").unwrap_or(expected);
    hex::encode(Sha256::digest(data)) == expected
}

// ── RegistryStorage impl ──────────────────────────────────────────────────────

impl RegistryStorage {
    // ── Repositories ─────────────────────────────────────────────────────────

    pub async fn list_repos(&self) -> Vec<String> {
        let idx = self.manifests.read().await;
        let mut repos: Vec<String> = idx.repos.iter().cloned().collect();
        repos.sort();
        repos
    }

    // ── Blobs ─────────────────────────────────────────────────────────────────

    pub async fn has_blob(&self, digest: &str) -> bool {
        self.open(digest).await.is_some()
    }

    /// Opens a blob. One whose file is gone is not there any more, in no
    /// repository, so that the next push brings it back.
    async fn open(&self, digest: &str) -> Option<Opened> {
        let blob = self.blobs.read().await.get(digest).cloned()?;
        let layer = match blob {
            Blob::Memory(data) => return Some(Opened::Memory(data)),
            Blob::File(layer) => layer,
        };
        match File::open(&layer.path).await {
            Ok(file) => Some(Opened::File(file, layer.length)),
            Err(error) => {
                tracing::warn!(%digest, %error, "the file of a layer cannot be opened");
                if error.kind() == ErrorKind::NotFound {
                    self.forget(digest, &layer).await;
                }
                None
            }
        }
    }

    /// Takes the blob away if it still has the file `gone`.
    async fn forget(&self, digest: &str, gone: &Arc<LayerFile>) {
        let mut blobs = self.blobs.write().await;
        let is_gone = |blob: &Blob| matches!(blob, Blob::File(it) if Arc::ptr_eq(it, gone));
        if blobs.get(digest).is_some_and(is_gone) {
            blobs.remove(digest);
            self.blob_refs.write().await.remove(digest);
        }
    }

    /// The whole content of a blob, for one that is known to be short.
    pub async fn get_blob(&self, digest: &str) -> Option<Bytes> {
        match self.open(digest).await? {
            Opened::Memory(data) => Some(data),
            Opened::File(mut file, _) => {
                let mut data = Vec::new();
                file.read_to_end(&mut data).await.ok()?;
                Some(data.into())
            }
        }
    }

    pub async fn blob_length(&self, digest: &str) -> Option<u64> {
        Some(match self.open(digest).await? {
            Opened::Memory(data) => data.len() as u64,
            Opened::File(_, length) => length,
        })
    }

    /// The content of a blob, read while it is sent.
    pub async fn blob_body(&self, digest: &str) -> Option<Body> {
        Some(match self.open(digest).await? {
            Opened::Memory(data) => Body::from(data),
            Opened::File(file, _) => Body::from_stream(ReaderStream::new(file)),
        })
    }

    /// Whether `repo` has this blob: it was pushed there, or mounted.
    pub async fn repo_has_blob(&self, digest: &str, repo: &str) -> bool {
        let refs = self.blob_refs.read().await;
        refs.get(digest).is_some_and(|repos| repos.contains(repo))
    }

    pub async fn store_blob(&self, digest: String, data: Bytes, repo: &str) {
        self.keep(digest, Blob::Memory(data), repo).await;
    }

    async fn keep(&self, digest: String, blob: Blob, repo: &str) {
        // Whoever takes both takes the blobs first. A new file takes the place
        // of an earlier one, which can be gone.
        let mut blobs = self.blobs.write().await;
        let mut refs = self.blob_refs.write().await;
        blobs.insert(digest.clone(), blob);
        refs.entry(digest.clone())
            .or_default()
            .insert(repo.to_string());
        debug!(digest = %digest, repo = %repo, "blob stored");
    }

    /// Cross-repo mount: link an existing blob into another repo.
    pub async fn mount_blob(&self, digest: &str, from_repo: &str, to_repo: &str) -> bool {
        let has = self.has_blob(digest).await;
        if has {
            let mut refs = self.blob_refs.write().await;
            let entry = refs.entry(digest.to_string()).or_default();
            if entry.contains(from_repo) {
                entry.insert(to_repo.to_string());
                debug!(digest = %digest, from = %from_repo, to = %to_repo, "blob mounted");
                return true;
            }
        }
        false
    }

    pub async fn delete_blob(&self, digest: &str, repo: &str) -> bool {
        if !self.has_blob(digest).await {
            return false;
        }
        let mut blobs = self.blobs.write().await;
        let mut refs = self.blob_refs.write().await;
        if let Some(repos) = refs.get_mut(digest) {
            if !repos.remove(repo) {
                return false;
            }
            if repos.is_empty() {
                refs.remove(digest);
                blobs.remove(digest);
                debug!(digest = %digest, "blob fully removed");
            }
            return true;
        }
        false
    }

    // ── Upload sessions ───────────────────────────────────────────────────────

    pub async fn start_upload(&self, repo: &str) -> String {
        let upload = Upload {
            repository: repo.to_string(),
            file: None,
            hash: Sha256::new(),
            length: 0,
        };
        let uuid = Uuid::new_v4().to_string();
        let upload = (repo.to_string(), Arc::new(Mutex::new(Some(upload))));
        self.uploads.write().await.insert(uuid.clone(), upload);
        debug!(uuid = %uuid, repo = %repo, "upload started");
        uuid
    }

    /// Whether the upload was begun in `repo`. It does not wait for a part that
    /// is coming in.
    pub async fn is_upload_of(&self, uuid: &str, repo: &str) -> bool {
        let uploads = self.uploads.read().await;
        uploads.get(uuid).is_some_and(|(of, _)| of == repo)
    }

    async fn upload(&self, uuid: &str) -> Result<Slot, UploadError> {
        let uploads = self.uploads.read().await;
        let slot = uploads.get(uuid).map(|(_, slot)| slot.clone());
        slot.ok_or(UploadError::Unknown)
    }

    /// Adds what comes in to an upload. Returns the length of all there is.
    pub async fn append_upload<E>(
        &self,
        uuid: &str,
        body: impl Stream<Item = Result<Bytes, E>> + Unpin,
    ) -> Result<u64, UploadError> {
        let slot = self.upload(uuid).await?;
        let mut slot = slot.lock().await;
        // It is put back when the body has ended. A request that is given up
        // before leaves a file nobody knows the content of.
        let mut upload = slot.take().ok_or(UploadError::Unknown)?;
        let result = upload.append_all(body, &self.folder, self.longest).await;
        let length = upload.length;
        if !matches!(result, Err(UploadError::Storage(_))) {
            *slot = Some(upload);
        }
        result?;
        debug!(uuid = %uuid, length, "upload chunk appended");
        Ok(length)
    }

    /// Ends an upload: compares the digest and keeps the file as a blob. The
    /// upload stays if the digest is another one. Returns the digest.
    pub async fn finish_upload(
        &self,
        uuid: &str,
        expected_digest: &str,
    ) -> Result<String, UploadError> {
        let slot = self.upload(uuid).await?;
        let mut slot = slot.lock().await;
        let hash = slot.as_ref().ok_or(UploadError::Unknown)?.hash.clone();
        let hash = hex::encode(hash.finalize());
        let expected = expected_digest.strip_prefix("sha256:");
        if hash != expected.unwrap_or(expected_digest) {
            return Err(UploadError::Digest);
        }
        let upload = slot.take().ok_or(UploadError::Unknown)?;
        self.uploads.write().await.remove(uuid);
        let digest = format!("sha256:{hash}");
        let blob = match upload.file {
            // The client begins again when it hears that.
            Some((_, path)) if !path.exists() => return Err(UploadError::Unknown),
            Some((_, path)) => Blob::File(Arc::new(LayerFile {
                path,
                length: upload.length,
            })),
            None => Blob::Memory(Bytes::new()),
        };
        self.keep(digest.clone(), blob, &upload.repository).await;
        Ok(digest)
    }

    /// `append_upload` with a part that is in memory. `None` if it is not taken.
    pub async fn patch_upload(&self, uuid: &str, data: Bytes) -> Option<usize> {
        let data = stream::iter([Ok::<_, Infallible>(data)]);
        let length = self.append_upload(uuid, data).await.ok()?;
        usize::try_from(length).ok()
    }

    /// `finish_upload` with a last part that is in memory. Returns the digest
    /// and the repository.
    pub async fn complete_upload(
        &self,
        uuid: &str,
        final_chunk: Bytes,
        expected_digest: &str,
    ) -> Result<(String, String), UploadError> {
        let slot = self.upload(uuid).await?;
        let repository = match slot.lock().await.as_ref() {
            Some(upload) => upload.repository.clone(),
            None => return Err(UploadError::Unknown),
        };
        let last = stream::iter([Ok::<_, Infallible>(final_chunk)]);
        self.append_upload(uuid, last).await?;
        let digest = self.finish_upload(uuid, expected_digest).await?;
        Ok((digest, repository))
    }

    /// The length of what has been sent.
    pub async fn upload_offset(&self, uuid: &str) -> Option<usize> {
        let slot = self.upload(uuid).await.ok()?;
        let length = slot.lock().await.as_ref()?.length;
        usize::try_from(length).ok()
    }

    pub async fn cancel_upload(&self, uuid: &str) -> bool {
        self.uploads.write().await.remove(uuid).is_some()
    }

    // ── Manifests ─────────────────────────────────────────────────────────────

    /// Look up by tag or digest reference.
    pub async fn get_manifest(&self, repo: &str, reference: &str) -> Option<ManifestEntry> {
        let idx = self.manifests.read().await;
        if reference.starts_with("sha256:") {
            idx.by_digest
                .get(&(repo.to_string(), reference.to_string()))
                .cloned()
        } else {
            // tag lookup
            let digest = idx.by_tag.get(&(repo.to_string(), reference.to_string()))?;
            idx.by_digest
                .get(&(repo.to_string(), digest.clone()))
                .cloned()
        }
    }

    pub async fn store_manifest(
        &self,
        repo: &str,
        reference: &str,
        content_type: String,
        data: Bytes,
        subject_digest: Option<String>,
        artifact_type: Option<String>,
    ) -> String {
        let digest = compute_digest(&data);
        let entry = ManifestEntry {
            digest: digest.clone(),
            content_type,
            data,
            subject_digest: subject_digest.clone(),
            artifact_type: artifact_type.clone(),
            created_at: Utc::now(),
        };
        let mut idx = self.manifests.write().await;
        idx.repos.insert(repo.to_string());
        idx.by_digest
            .insert((repo.to_string(), digest.clone()), entry);
        // If reference is a tag, track the tag→digest mapping
        if !reference.starts_with("sha256:") {
            idx.by_tag
                .insert((repo.to_string(), reference.to_string()), digest.clone());
        }
        // OCI 1.1 referrers index
        if let Some(subj) = subject_digest {
            idx.referrers.entry(subj).or_default().push(digest.clone());
        }
        debug!(repo = %repo, reference = %reference, digest = %digest, "manifest stored");
        digest
    }

    pub async fn delete_manifest(&self, repo: &str, reference: &str) -> bool {
        let mut idx = self.manifests.write().await;
        let digest = if reference.starts_with("sha256:") {
            reference.to_string()
        } else {
            match idx
                .by_tag
                .remove(&(repo.to_string(), reference.to_string()))
            {
                Some(d) => d,
                None => return false,
            }
        };
        let removed = idx.by_digest.remove(&(repo.to_string(), digest)).is_some();
        // Remove from repo if no manifests remain
        let still_has = idx.by_digest.keys().any(|(r, _)| r == repo);
        if !still_has {
            idx.repos.remove(repo);
        }
        removed
    }

    pub async fn list_tags(&self, repo: &str) -> Vec<String> {
        let idx = self.manifests.read().await;
        let mut tags: Vec<String> = idx
            .by_tag
            .keys()
            .filter(|(r, _)| r == repo)
            .map(|(_, t)| t.clone())
            .collect();
        tags.sort();
        tags
    }

    /// OCI 1.1 referrers: find all manifests that have `subject = digest`.
    pub async fn get_referrers(
        &self,
        subject_digest: &str,
        artifact_type_filter: Option<&str>,
    ) -> Vec<Descriptor> {
        self.referrers(None, subject_digest, artifact_type_filter)
            .await
    }

    /// The same, of the manifests that `repo` has.
    pub async fn get_referrers_in(
        &self,
        repo: &str,
        subject_digest: &str,
        artifact_type_filter: Option<&str>,
    ) -> Vec<Descriptor> {
        self.referrers(Some(repo), subject_digest, artifact_type_filter)
            .await
    }

    async fn referrers(
        &self,
        repo: Option<&str>,
        subject_digest: &str,
        artifact_type_filter: Option<&str>,
    ) -> Vec<Descriptor> {
        let idx = self.manifests.read().await;
        let manifest_digests = match idx.referrers.get(subject_digest) {
            Some(v) => v.clone(),
            None => return vec![],
        };
        let mut descriptors = Vec::new();
        for digest in manifest_digests {
            for ((of, d), entry) in &idx.by_digest {
                if d == &digest && repo.is_none_or(|repo| repo == of) {
                    if let Some(filter) = artifact_type_filter {
                        if entry.artifact_type.as_deref() != Some(filter) {
                            continue;
                        }
                    }
                    descriptors.push(Descriptor {
                        media_type: entry.content_type.clone(),
                        size: entry.data.len() as i64,
                        digest: entry.digest.clone(),
                        platform: None,
                        artifact_type: entry.artifact_type.clone(),
                        annotations: None,
                        urls: None,
                    });
                    break;
                }
            }
        }
        descriptors
    }

    // ── Garbage collection ────────────────────────────────────────────────────

    pub async fn gc(&self) -> GcStats {
        let idx = self.manifests.read().await;

        // Collect all blob digests referenced by manifests
        let mut live_blobs: HashSet<String> = HashSet::new();
        for entry in idx.by_digest.values() {
            // Parse the manifest to find layer/config digests
            if let Ok(manifest) =
                serde_json::from_slice::<crate::harbor::models::ImageManifest>(&entry.data)
            {
                live_blobs.insert(manifest.config.digest.clone());
                for layer in &manifest.layers {
                    live_blobs.insert(layer.digest.clone());
                }
            }
            // Also keep the manifest blob itself
            live_blobs.insert(entry.digest.clone());
        }
        drop(idx);

        // Remove unreferenced blobs
        let mut blobs = self.blobs.write().await;
        let before = blobs.len();
        blobs.retain(|digest, _| live_blobs.contains(digest));
        let removed = before - blobs.len();

        let mut refs = self.blob_refs.write().await;
        refs.retain(|digest, _| live_blobs.contains(digest));

        GcStats {
            blobs_removed: removed,
            blobs_retained: blobs.len(),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct GcStats {
    pub blobs_removed: usize,
    pub blobs_retained: usize,
}

use serde::Serialize;

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn store_and_retrieve_blob() {
        let s = RegistryStorage::default();
        let data = Bytes::from_static(b"hello world");
        let digest = compute_digest(&data);
        s.store_blob(digest.clone(), data.clone(), "myrepo").await;
        assert!(s.has_blob(&digest).await);
        assert_eq!(s.get_blob(&digest).await.unwrap(), data);
    }

    #[tokio::test]
    async fn upload_session_lifecycle() {
        let s = RegistryStorage::default();
        let uuid = s.start_upload("myrepo").await;
        let offset = s.patch_upload(&uuid, Bytes::from_static(b"chunk1")).await;
        assert_eq!(offset, Some(6));
        let digest = compute_digest(b"chunk1");
        let result = s.complete_upload(&uuid, Bytes::new(), &digest).await;
        assert!(result.is_ok());
        assert!(s.has_blob(&digest).await);
    }

    #[tokio::test]
    async fn upload_digest_mismatch() {
        let s = RegistryStorage::default();
        let uuid = s.start_upload("myrepo").await;
        s.patch_upload(&uuid, Bytes::from_static(b"real data"))
            .await;
        let result = s
            .complete_upload(
                &uuid,
                Bytes::new(),
                "sha256:0000000000000000000000000000000000000000000000000000000000000000",
            )
            .await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn manifest_store_and_tag() {
        let s = RegistryStorage::default();
        let data = Bytes::from_static(b"{\"schemaVersion\":2}");
        let digest = s
            .store_manifest(
                "library/ubuntu",
                "latest",
                "application/vnd.oci.image.manifest.v1+json".to_string(),
                data,
                None,
                None,
            )
            .await;
        assert!(digest.starts_with("sha256:"));
        let by_tag = s.get_manifest("library/ubuntu", "latest").await;
        let by_digest = s.get_manifest("library/ubuntu", &digest).await;
        assert!(by_tag.is_some());
        assert!(by_digest.is_some());
        let tags = s.list_tags("library/ubuntu").await;
        assert_eq!(tags, vec!["latest"]);
    }

    #[tokio::test]
    async fn cross_repo_mount() {
        let s = RegistryStorage::default();
        let data = Bytes::from_static(b"layer data");
        let digest = compute_digest(&data);
        s.store_blob(digest.clone(), data, "src/repo").await;
        let mounted = s.mount_blob(&digest, "src/repo", "dst/repo").await;
        assert!(mounted);
    }

    #[tokio::test]
    async fn gc_removes_unreferenced_blobs() {
        let s = RegistryStorage::default();
        let data = Bytes::from_static(b"orphan blob");
        let digest = compute_digest(&data);
        s.store_blob(digest.clone(), data, "myrepo").await;
        // no manifest references this blob
        let stats = s.gc().await;
        assert_eq!(stats.blobs_removed, 1);
    }
}
