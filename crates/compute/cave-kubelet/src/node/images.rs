// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The images of this node: when one is pulled and with whose password,
//! which ones are there, and which are removed when the disk fills.
//!
//! `<root>/<name>.json` says what an image is made of. The blobs belong to
//! [`RegistryClient`] and the unpacked layers to the engine; both are only
//! removed together with the last image that needs them.

use async_trait::async_trait;
use cave_cri::auth::AuthScheme;
use cave_cri::models::{ImageReference, OciImage};
use cave_cri::registry::RegistryClient;
use chrono::{DateTime, Duration, Utc};
use dashmap::DashMap;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PullPolicy {
    Always,
    IfNotPresent,
    Never,
}

/// The policy of a container. The apiserver writes one into every pod; where
/// there is none the tag decides, as it does there.
pub fn policy(named: Option<&str>, image: &str) -> PullPolicy {
    match named {
        Some("Always") => PullPolicy::Always,
        Some("IfNotPresent") => PullPolicy::IfNotPresent,
        Some("Never") => PullPolicy::Never,
        _ => {
            let image = ImageReference::parse(image);
            match (image.digest, image.tag.as_deref()) {
                (None, None | Some("latest")) => PullPolicy::Always,
                _ => PullPolicy::IfNotPresent,
            }
        }
    }
}

#[derive(Deserialize)]
struct Entry {
    username: Option<String>,
    password: Option<String>,
    auth: Option<String>,
}

/// The entries of a pull secret that are for `image`, the most exact first
/// (`pkg/credentialprovider/keyring.go`). `is_old` is the form of
/// `.dockercfg`, which has no `auths` around them.
pub fn credentials(secret: &[u8], is_old: bool, image: &str) -> Result<Vec<AuthScheme>, String> {
    use base64::Engine;
    type Entries = std::collections::BTreeMap<String, Entry>;
    #[derive(Deserialize)]
    struct Config {
        #[serde(default)]
        auths: Entries,
    }
    // Without what was read: that would be a password in a message.
    let unreadable = |_| "the pull secret cannot be read".to_string();
    let entries: Entries = match is_old {
        true => serde_json::from_slice(secret).map_err(unreadable)?,
        false => {
            serde_json::from_slice::<Config>(secret)
                .map_err(unreadable)?
                .auths
        }
    };
    let image = ImageReference::parse(image);
    let mut found: Vec<(String, AuthScheme)> = Vec::new();
    for (place, entry) in entries {
        let place = place
            .trim_start_matches("https://")
            .trim_start_matches("http://");
        let place = place.trim_end_matches('/');
        let place = place
            .strip_suffix("/v1")
            .or(place.strip_suffix("/v2"))
            .unwrap_or(place);
        let (host, path) = place.split_once('/').unwrap_or((place, ""));
        let host = match host {
            "index.docker.io" | "registry-1.docker.io" => "docker.io",
            host => host,
        };
        let below = image.repository.strip_prefix(path);
        let is_below = path.is_empty() || below.is_some_and(|b| b.is_empty() || b.starts_with('/'));
        if !is_host(host, &image.registry) || !is_below {
            continue;
        }
        let of_auth = entry.auth.filter(|auth| !auth.is_empty()).and_then(|auth| {
            let text = base64::engine::general_purpose::STANDARD
                .decode(auth.trim())
                .ok()?;
            let text = String::from_utf8(text).ok()?;
            let (user, password) = text.trim_end_matches('\0').split_once(':')?;
            Some((user.to_string(), password.to_string()))
        });
        let named = entry
            .username
            .filter(|user| !user.is_empty())
            .zip(entry.password);
        if let Some((username, password)) = of_auth.or(named) {
            found.push((place.into(), AuthScheme::Basic { username, password }));
        }
    }
    found.sort_by(|(a, _), (b, _)| b.cmp(a));
    Ok(found.into_iter().map(|(_, scheme)| scheme).collect())
}

/// Whether `pattern`, in which `*` stands for a part of a name, is the
/// registry `host`.
fn is_host(pattern: &str, host: &str) -> bool {
    let split = |name: &str| -> (Vec<String>, Option<String>) {
        let (name, port) = match name.rsplit_once(':') {
            Some((name, port)) => (name, Some(port.to_string())),
            None => (name, None),
        };
        (name.split('.').map(str::to_lowercase).collect(), port)
    };
    let ((pattern, pattern_port), (host, port)) = (split(pattern), split(host));
    let is_part = |(pattern, part): (&String, &String)| match pattern.split_once('*') {
        None => pattern == part,
        Some((start, end)) => {
            part.len() >= start.len() + end.len() && part.starts_with(start) && part.ends_with(end)
        }
    };
    pattern_port == port && pattern.len() == host.len() && pattern.iter().zip(&host).all(is_part)
}

/// When images are removed, in percent of the disk they are on.
#[derive(Debug, Clone, Copy)]
pub struct ImageLimits {
    /// From here on images are removed,
    pub high_percent: u8,
    /// until this is reached.
    pub low_percent: u8,
    /// One that was there for less than this stays.
    pub min_age_seconds: i64,
}

impl Default for ImageLimits {
    /// The defaults of the kubelet: 85, 80 and two minutes.
    fn default() -> Self {
        Self {
            high_percent: 85,
            low_percent: 80,
            min_age_seconds: 120,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KnownImage {
    pub image: OciImage,
    pub used_at: DateTime<Utc>,
}

/// Where images come from.
#[async_trait]
pub trait ImageSource: Send + Sync + 'static {
    /// The image `name` if all of it is there. It counts as used now.
    fn find(&self, name: &str) -> Option<OciImage>;
    /// Pull the image `name` with the first of `credentials` the registry
    /// takes, or without if there are none.
    async fn pull(&self, name: &str, credentials: &[AuthScheme]) -> Result<OciImage, String>;
    fn list(&self) -> Vec<KnownImage>;
    /// Forget images, the one that was not used for the longest time first,
    /// until `free` bytes of blobs are gone. `used` are the digests of the
    /// images containers are made of. Returns the images that are left; the
    /// layers of the others can go. Nothing may be pulled meanwhile.
    fn forget(
        &self,
        used: &BTreeSet<String>,
        limits: &ImageLimits,
        free: u64,
        now: DateTime<Utc>,
    ) -> std::io::Result<Vec<OciImage>>;
}

/// The name under which an image is known, or why it is none.
pub fn full_name(image: &str) -> Result<String, String> {
    let mut image = ImageReference::parse_checked(image).map_err(|e| e.to_string())?;
    if image.tag.is_none() && image.digest.is_none() {
        image.tag = Some("latest".into());
    }
    Ok(image.full_reference())
}

/// The images on the disk.
pub struct Images {
    records: PathBuf,
    client: RegistryClient,
    /// One pull of an image at a time; whoever comes second finds it.
    pulls: DashMap<String, Arc<tokio::sync::Mutex<()>>>,
}

impl Images {
    /// The images in `root`, which nothing else uses.
    pub fn new(root: PathBuf) -> Self {
        Self {
            records: root.join("known"),
            client: RegistryClient::new(root),
            pulls: DashMap::new(),
        }
    }

    fn record(&self, name: &str) -> PathBuf {
        let file: String = name
            .bytes()
            .map(|byte| match byte {
                b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'.' | b'-' => char::from(byte).into(),
                byte => format!("_{byte:02x}"),
            })
            .collect();
        // Names can be longer than those of files.
        match file.len() > 200 {
            true => {
                let digest = cave_cri::content::digest::Digest::compute(
                    cave_cri::content::digest::DigestAlgorithm::Sha256,
                    name.as_bytes(),
                );
                self.records.join(format!("{}.json", digest.hex()))
            }
            false => self.records.join(format!("{file}.json")),
        }
    }

    fn remember(&self, name: &str, image: &OciImage) -> std::io::Result<()> {
        let known = KnownImage {
            image: image.clone(),
            used_at: Utc::now(),
        };
        std::fs::create_dir_all(&self.records)?;
        let record = self.record(name);
        let new = record.with_extension(format!("new-{}", uuid::Uuid::new_v4().simple()));
        std::fs::write(&new, serde_json::to_vec(&known)?)?;
        std::fs::rename(new, record)
    }

    /// All images with the file that says so.
    fn known(&self) -> Vec<(PathBuf, KnownImage)> {
        let files = std::fs::read_dir(&self.records)
            .into_iter()
            .flatten()
            .flatten();
        let files = files.map(|file| file.path());
        let files = files.filter(|path| path.extension().is_some_and(|e| e == "json"));
        files
            .filter_map(|path| {
                let known = serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
                Some((path, known))
            })
            .collect()
    }
}

#[async_trait]
impl ImageSource for Images {
    fn find(&self, name: &str) -> Option<OciImage> {
        let record = self.record(name);
        let known: KnownImage = serde_json::from_slice(&std::fs::read(&record).ok()?).ok()?;
        let is_there = |path: &Option<PathBuf>| path.as_ref().is_some_and(|path| path.exists());
        if !known
            .image
            .layers
            .iter()
            .all(|layer| is_there(&layer.local_path))
        {
            return None;
        }
        self.remember(name, &known.image).ok();
        Some(known.image)
    }

    async fn pull(&self, name: &str, credentials: &[AuthScheme]) -> Result<OciImage, String> {
        let turn = self.pulls.entry(name.into()).or_default().clone();
        let _turn = turn.lock().await;
        let nobody = [AuthScheme::None];
        let credentials = if credentials.is_empty() {
            &nobody
        } else {
            credentials
        };
        let mut problem = String::new();
        for credentials in credentials {
            match self.client.pull_image_as(name, credentials).await {
                Ok(image) => {
                    self.remember(name, &image).map_err(|e| e.to_string())?;
                    return Ok(image);
                }
                Err(e) => problem = e.to_string(),
            }
        }
        Err(problem)
    }

    fn list(&self) -> Vec<KnownImage> {
        self.known().into_iter().map(|(_, known)| known).collect()
    }

    fn forget(
        &self,
        used: &BTreeSet<String>,
        limits: &ImageLimits,
        mut free: u64,
        now: DateTime<Utc>,
    ) -> std::io::Result<Vec<OciImage>> {
        let mut known = self.known();
        known.sort_by_key(|(_, known)| known.used_at);
        let age = Duration::seconds(limits.min_age_seconds);
        let mut left = Vec::new();
        for (record, known) in known {
            let is_young = now - known.image.pulled_at < age || now - known.used_at < age;
            if free == 0 || is_young || used.contains(&known.image.digest) {
                left.push(known.image);
                continue;
            }
            std::fs::remove_file(&record)?;
            tracing::info!(image = %known.image.reference, "removed to have room on the disk");
            // Unpacked it takes at least as much again.
            free = free.saturating_sub(known.image.size_bytes.saturating_mul(2).max(1));
        }
        let blobs = |image: &OciImage| {
            let layers = image
                .layers
                .iter()
                .filter_map(|layer| layer.local_path.clone());
            layers
                .chain([self.client.blob_cache_path(&image.digest)])
                .collect::<Vec<_>>()
        };
        let needed: BTreeSet<PathBuf> = left.iter().flat_map(blobs).collect();
        let folder = self.client.blob_cache_path("x");
        let folder = folder.parent().unwrap_or(&folder);
        for blob in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            if !needed.contains(&blob.path()) && blob.file_type()?.is_file() {
                std::fs::remove_file(blob.path())?;
            }
        }
        Ok(left)
    }
}
