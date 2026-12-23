// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The volumes of the pods of this node.
//!
//! ```text
//! <root>/<uid of the pod>/
//!   volumes/<volume>            what is mounted into the containers
//!   parts/<container>/<number>  parts of volumes (`subPath`)
//! ```
//!
//! `emptyDir`, `hostPath`, `configMap`, `secret`, `downwardAPI` and
//! `projected` work. Every other kind is an error that names it.
//!
//! Config maps, secrets and the like are written the way the kubelet does it
//! (`pkg/volume/util/atomic_writer.go`): all files into a new folder, then
//! one link, `..data`, is moved to it. So a program sees the old files or
//! the new ones and never some of both.

use super::cluster::{Cluster, Lookup, Problem, Token, TokenWish};
use super::env::{self, Surroundings};
use super::{compute, mounts, quantity};
use cave_cri::models::{Mount, MountPropagation, MountType};
use chrono::Utc;
use dashmap::DashMap;
use k8s_openapi::api::core::v1::{
    Container, DownwardAPIVolumeFile, EmptyDirVolumeSource, HostPathVolumeSource, KeyToPath, Pod,
    ServiceAccountTokenProjection, Volume,
};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;
use std::os::unix::fs::{chown, symlink, FileTypeExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use tokio::sync::OwnedMutexGuard;

/// The link that all files of a volume lead through.
const DATA: &str = "..data";
const NEW_DATA: &str = "..data_tmp";
const DEFAULT_MODE: i32 = 0o644;
const TOKEN_SECONDS: i64 = 3600;

/// One file of a volume.
#[derive(Debug, Clone, PartialEq, Eq)]
struct File {
    content: Vec<u8>,
    mode: u32,
    owner: Option<u32>,
}

type Files = BTreeMap<String, File>;

pub struct Volumes {
    root: PathBuf,
    cluster: Arc<dyn Cluster>,
    tokens: DashMap<TokenWish, Token>,
    /// One at a time works on the volumes of a pod.
    turns: DashMap<String, Arc<tokio::sync::Mutex<()>>>,
}

fn uid(pod: &Pod) -> &str {
    pod.metadata.uid.as_deref().unwrap_or_default()
}

fn volumes(pod: &Pod) -> impl Iterator<Item = &Volume> {
    pod.spec
        .iter()
        .flat_map(|spec| spec.volumes.iter().flatten())
}

/// The group that owns the volumes of a pod.
fn group(pod: &Pod) -> Option<u32> {
    let context = pod.spec.as_ref()?.security_context.as_ref()?;
    u32::try_from(context.fs_group?).ok()
}

/// The user of all containers, if it is the same for all.
fn user(pod: &Pod) -> Option<u32> {
    let spec = pod.spec.as_ref()?;
    let of_pod = spec.security_context.as_ref().and_then(|c| c.run_as_user);
    let init = spec.init_containers.iter().flatten();
    let users = init.chain(&spec.containers).map(|container| {
        let own = container.security_context.as_ref();
        own.and_then(|c| c.run_as_user).or(of_pod)
    });
    let users: BTreeSet<Option<i64>> = users.collect();
    match users.into_iter().collect::<Vec<_>>()[..] {
        [Some(user)] => u32::try_from(user).ok(),
        _ => None,
    }
}

impl Volumes {
    pub fn new(root: PathBuf, cluster: Arc<dyn Cluster>) -> Self {
        Self {
            root,
            cluster,
            tokens: DashMap::new(),
            turns: DashMap::new(),
        }
    }

    /// The folder of a pod.
    pub fn folder(&self, uid: &str) -> PathBuf {
        self.root.join(uid)
    }

    pub fn place(&self, uid: &str, volume: &str) -> PathBuf {
        self.folder(uid).join("volumes").join(volume)
    }

    async fn turn(&self, uid: &str) -> OwnedMutexGuard<()> {
        let turn = self.turns.entry(uid.into()).or_default().clone();
        turn.lock_owned().await
    }

    /// Bring all volumes of `pod` to what they should be now. It can be
    /// called again at any time, and is, to update what is mounted.
    pub async fn prepare(&self, pod: &Pod, around: &Surroundings) -> Result<(), String> {
        let turn = self.turn(uid(pod)).await;
        self.prepare_in(turn, pod, around).await
    }

    async fn prepare_in(
        &self,
        turn: OwnedMutexGuard<()>,
        pod: &Pod,
        around: &Surroundings,
    ) -> Result<(), String> {
        // The work on the files keeps its turn if the caller goes away.
        let turn = Arc::new(turn);
        for volume in volumes(pod) {
            let done = self.volume(pod, volume, around, turn.clone()).await;
            done.map_err(|why| format!("volume {:?}: {why}", volume.name))?;
        }
        Ok(())
    }

    /// [`prepare`](Self::prepare) for a pod that runs. If its folder is gone
    /// it has ended, and nothing is made.
    pub async fn refresh(&self, pod: &Pod, around: &Surroundings) -> Result<(), String> {
        let turn = self.turn(uid(pod)).await;
        if !self.folder(uid(pod)).join("volumes").exists() {
            return Ok(());
        }
        self.prepare_in(turn, pod, around).await
    }

    async fn volume(
        &self,
        pod: &Pod,
        volume: &Volume,
        around: &Surroundings,
        turn: Arc<OwnedMutexGuard<()>>,
    ) -> Result<(), String> {
        let place = self.place(uid(pod), &volume.name);
        if let Some(source) = &volume.host_path {
            return check_host_path(source);
        }
        if let Some(source) = &volume.empty_dir {
            return empty_dir(pod, source, &place, around)
                .map_err(|e| format!("the folder cannot be made: {e}"));
        }
        // These are secrets, or may contain some.
        let in_memory = volume.secret.is_some() || volume.projected.is_some();
        let files = self.files(pod, volume, around).await;
        let files = match files {
            Ok(files) => files,
            Err(Problem::Away(why)) if place.join(DATA).exists() => {
                tracing::warn!(pod = uid(pod), volume = %volume.name, "stays as it is: {why}");
                return Ok(());
            }
            Err(Problem::Away(why) | Problem::Refused(why)) => return Err(why),
        };
        let group = group(pod);
        let written = tokio::task::spawn_blocking(move || {
            let _turn = turn;
            std::fs::create_dir_all(&place)?;
            if in_memory && !mounts::is_mounted(&place)? {
                mounts::memory(&place, None)?;
            }
            write_files(&place, &files, group)
        });
        let written = written.await.map_err(|e| e.to_string())?;
        written.map_err(|e| format!("the files cannot be written: {e}"))
    }

    /// The files of a volume that is made of objects of the cluster.
    async fn files(
        &self,
        pod: &Pod,
        volume: &Volume,
        around: &Surroundings,
    ) -> Result<Files, Problem> {
        if let Some(source) = &volume.config_map {
            let mode = source.default_mode.unwrap_or(DEFAULT_MODE);
            let optional = source.optional == Some(true);
            let items = source.items.as_deref();
            return self
                .config_map(pod, &source.name, items, mode, optional)
                .await;
        }
        if let Some(source) = &volume.secret {
            let mode = source.default_mode.unwrap_or(DEFAULT_MODE);
            let optional = source.optional == Some(true);
            let name = source.secret_name.as_deref().unwrap_or_default();
            let items = source.items.as_deref();
            return self.secret(pod, name, items, mode, optional).await;
        }
        if let Some(source) = &volume.downward_api {
            let mode = source.default_mode.unwrap_or(DEFAULT_MODE);
            let items = source.items.as_deref().unwrap_or_default();
            return downward(pod, items, mode, around);
        }
        let Some(source) = &volume.projected else {
            return Err(Problem::Refused(format!(
                "volumes of the kind {} are not supported on this node",
                kind(volume)
            )));
        };
        let default = source.default_mode.unwrap_or(DEFAULT_MODE);
        let mut files = Files::new();
        for source in source.sources.iter().flatten() {
            let more = if let Some(from) = &source.config_map {
                let optional = from.optional == Some(true);
                let items = from.items.as_deref();
                self.config_map(pod, &from.name, items, default, optional)
                    .await?
            } else if let Some(from) = &source.secret {
                let optional = from.optional == Some(true);
                let items = from.items.as_deref();
                self.secret(pod, &from.name, items, default, optional)
                    .await?
            } else if let Some(from) = &source.downward_api {
                let items = from.items.as_deref().unwrap_or_default();
                downward(pod, items, default, around)?
            } else if let Some(from) = &source.service_account_token {
                self.token(pod, from, default).await?
            } else {
                let why = "a source of this projected volume is not supported on this node";
                return Err(Problem::Refused(why.into()));
            };
            files.extend(more);
        }
        Ok(files)
    }

    async fn config_map(
        &self,
        pod: &Pod,
        name: &str,
        items: Option<&[KeyToPath]>,
        mode: i32,
        optional: bool,
    ) -> Result<Files, Problem> {
        let namespace = pod.metadata.namespace.as_deref().unwrap_or("default");
        let map = match self.cluster.config_map(namespace, name).await? {
            Lookup::Found(map) => map,
            Lookup::Missing(_) if optional => return Ok(Files::new()),
            Lookup::Missing(why) => return Err(Problem::Refused(why)),
        };
        let text = map.data.unwrap_or_default().into_iter();
        let text = text.map(|(key, value)| (key, value.into_bytes()));
        let bytes = map.binary_data.unwrap_or_default().into_iter();
        let all = text.chain(bytes.map(|(key, value)| (key, value.0)));
        chosen(all.collect(), items, mode, optional).map_err(Problem::Refused)
    }

    async fn secret(
        &self,
        pod: &Pod,
        name: &str,
        items: Option<&[KeyToPath]>,
        mode: i32,
        optional: bool,
    ) -> Result<Files, Problem> {
        let namespace = pod.metadata.namespace.as_deref().unwrap_or("default");
        let secret = match self.cluster.secret(namespace, name).await? {
            Lookup::Found(secret) => secret,
            Lookup::Missing(_) if optional => return Ok(Files::new()),
            Lookup::Missing(why) => return Err(Problem::Refused(why)),
        };
        let data = secret.data.unwrap_or_default().into_iter();
        let all = data.map(|(key, value)| (key, value.0)).collect();
        chosen(all, items, mode, optional).map_err(Problem::Refused)
    }

    async fn token(
        &self,
        pod: &Pod,
        source: &ServiceAccountTokenProjection,
        default: i32,
    ) -> Result<Files, Problem> {
        let text = |value: &Option<String>| value.clone().unwrap_or_default();
        let account = pod
            .spec
            .as_ref()
            .and_then(|s| s.service_account_name.clone());
        let wish = TokenWish {
            namespace: text(&pod.metadata.namespace),
            account: account.unwrap_or_else(|| "default".into()),
            audience: source
                .audience
                .clone()
                .filter(|audience| !audience.is_empty()),
            seconds: source.expiration_seconds.unwrap_or(TOKEN_SECONDS),
            pod_name: text(&pod.metadata.name),
            pod_uid: text(&pod.metadata.uid),
        };
        let known = self.tokens.get(&wish).map(|token| token.clone());
        let token = match known.filter(|token| !is_old(token)) {
            Some(token) => token,
            None => {
                let token = self.cluster.token(&wish).await?;
                self.tokens.insert(wish, token.clone());
                token
            }
        };
        let owner = user(pod);
        let mode = match owner.is_some() || group(pod).is_some() {
            true => 0o600,
            false => default as u32,
        };
        let file = File {
            content: token.text.into_bytes(),
            mode,
            owner,
        };
        check_path(&source.path).map_err(Problem::Refused)?;
        Ok([(source.path.clone(), file)].into())
    }

    /// Ask for new tokens the next time.
    pub fn forget_tokens(&self) {
        self.tokens.clear();
    }

    /// The mounts of `container`, whose environment is `env`. The volumes
    /// have to be there.
    pub fn mounts(
        &self,
        pod: &Pod,
        container: &Container,
        env: &HashMap<String, String>,
    ) -> Result<Vec<Mount>, String> {
        let mut made = Vec::new();
        for (n, wanted) in container.volume_mounts.iter().flatten().enumerate() {
            let volume = volumes(pod).find(|volume| volume.name == wanted.name);
            let volume = volume.ok_or_else(|| format!("there is no volume {:?}", wanted.name))?;
            if wanted.recursive_read_only.as_deref() == Some("Enabled") {
                return Err("recursiveReadOnly is not supported on this node".into());
            }
            let mut source = match &volume.host_path {
                Some(path) => PathBuf::from(&path.path),
                None => self.place(uid(pod), &volume.name),
            };
            let is_written_here = volume.host_path.is_none() && volume.empty_dir.is_none();
            let read_only = wanted.read_only == Some(true) || is_written_here;
            let sub = match &wanted.sub_path_expr {
                Some(text) if !text.is_empty() => {
                    let sub = env::expand(text, |name| env.get(name).cloned());
                    if sub.contains("$(") {
                        return Err(format!("failed to expand subPath of {:?}", wanted.name));
                    }
                    Some(sub)
                }
                _ => wanted.sub_path.clone().filter(|sub| !sub.is_empty()),
            };
            if let Some(sub) = sub {
                let parts = self.folder(uid(pod)).join("parts");
                let target = parts.join(&container.name).join(n.to_string());
                mounts::part(&source, Path::new(&sub), &target, !is_written_here)
                    .map_err(|e| format!("failed to prepare subPath of {:?}: {e}", wanted.name))?;
                source = target;
            }
            let path = Path::new("/").join(&wanted.mount_path);
            made.push(Mount {
                source,
                destination: path,
                read_only,
                mount_type: MountType::Bind,
                propagation: match wanted.mount_propagation.as_deref() {
                    Some("HostToContainer") => MountPropagation::HostToContainer,
                    Some("Bidirectional") => MountPropagation::Bidirectional,
                    _ => MountPropagation::Private,
                },
            });
        }
        Ok(made)
    }

    /// The first `emptyDir` of the pod with more in it than it may have, in
    /// the words of an eviction.
    pub fn over_limit(&self, pod: &Pod) -> Option<String> {
        volumes(pod).find_map(|volume| {
            let source = volume.empty_dir.as_ref()?;
            let limit = &source.size_limit.as_ref()?.0;
            let bytes = quantity::value(limit).filter(|bytes| *bytes > 0)?;
            let used = mounts::usage(&self.place(uid(pod), &volume.name));
            (used > bytes as u64).then(|| {
                let name = &volume.name;
                format!("Usage of EmptyDir volume {name:?} exceeds the limit {limit:?}. ")
            })
        })
    }

    /// Take the volumes of a pod away. Its containers have to be gone.
    pub async fn clear(&self, uid: &str) -> Result<(), String> {
        let folder = self.folder(uid);
        self.take_away(uid, vec![folder.join("parts"), folder.join("volumes")])
            .await
    }

    /// Take everything of a pod away.
    pub async fn remove(&self, uid: &str) -> Result<(), String> {
        self.take_away(uid, vec![self.folder(uid)]).await?;
        self.turns.remove(uid);
        Ok(())
    }

    async fn take_away(&self, uid: &str, folders: Vec<PathBuf>) -> Result<(), String> {
        let turn = self.turn(uid).await;
        self.tokens.retain(|wish, _| wish.pod_uid != uid);
        let gone = tokio::task::spawn_blocking(move || {
            let _turn = turn;
            folders.iter().try_for_each(|folder| mounts::remove(folder))
        });
        let gone = gone.await.map_err(|e| e.to_string())?;
        gone.map_err(|e| e.to_string())
    }
}

/// A token is replaced when four fifths of its time are over, or after a
/// day (`pkg/kubelet/token/token_manager.go`).
fn is_old(token: &Token) -> bool {
    let time = token.expires_at - token.issued_at;
    let age = Utc::now() - token.issued_at;
    age > time * 4 / 5 || age > chrono::Duration::days(1)
}

/// The kind of a volume as it is written in a pod.
fn kind(volume: &Volume) -> String {
    let value = serde_json::to_value(volume).unwrap_or_default();
    let members = value.as_object().into_iter().flatten();
    let kind = members.map(|(key, _)| key).find(|key| *key != "name");
    kind.cloned().unwrap_or_else(|| "unknown".into())
}

/// A path in a volume leads down and is not one of the links used here.
fn check_path(path: &str) -> Result<(), String> {
    let parts = Path::new(path).components();
    let plain = parts
        .clone()
        .all(|part| matches!(part, Component::Normal(_)));
    if path.is_empty() || !plain || path.starts_with("..") || path.contains('\0') {
        return Err(format!("invalid path in the volume: {path:?}"));
    }
    Ok(())
}

/// The files for the keys of a config map or secret.
fn chosen(
    mut all: BTreeMap<String, Vec<u8>>,
    items: Option<&[KeyToPath]>,
    default: i32,
    optional: bool,
) -> Result<Files, String> {
    let file = |content, mode: i32| File {
        content,
        mode: mode as u32,
        owner: None,
    };
    let mut files = Files::new();
    let Some(items) = items.filter(|items| !items.is_empty()) else {
        for (key, content) in all {
            check_path(&key)?;
            files.insert(key, file(content, default));
        }
        return Ok(files);
    };
    for item in items {
        check_path(&item.path)?;
        // Two paths can show the same key.
        match all.get_mut(&item.key) {
            Some(content) => {
                let made = file(content.clone(), item.mode.unwrap_or(default));
                files.insert(item.path.clone(), made);
            }
            None if optional => {}
            None => return Err(format!("references non-existent config key: {}", item.key)),
        }
    }
    Ok(files)
}

fn downward(
    pod: &Pod,
    items: &[DownwardAPIVolumeFile],
    default: i32,
    around: &Surroundings,
) -> Result<Files, Problem> {
    let mut files = Files::new();
    for item in items {
        check_path(&item.path).map_err(Problem::Refused)?;
        let value = match (&item.field_ref, &item.resource_field_ref) {
            (Some(field), _) => env::field(pod, &field.field_path, around),
            (None, Some(resource)) => env::resource(pod, None, resource, around),
            (None, None) => Err(format!("{:?} has no source", item.path)),
        };
        let file = File {
            content: value.map_err(Problem::Refused)?.into_bytes(),
            mode: item.mode.unwrap_or(default) as u32,
            owner: None,
        };
        files.insert(item.path.clone(), file);
    }
    Ok(files)
}

fn check_host_path(source: &HostPathVolumeSource) -> Result<(), String> {
    let path = Path::new(&source.path);
    let make = |made: io::Result<()>| {
        made.map_err(|e| format!("{} cannot be created: {e}", path.display()))
    };
    let kind = source.type_.as_deref().unwrap_or("");
    match kind {
        "DirectoryOrCreate" if !path.exists() => make(std::fs::create_dir_all(path))?,
        "FileOrCreate" if !path.exists() => make(std::fs::File::create(path).map(drop))?,
        _ => {}
    }
    let found = std::fs::metadata(path).map(|meta| meta.file_type());
    let is = |test: fn(&std::fs::FileType) -> bool| found.as_ref().is_ok_and(test);
    let (good, what) = match kind {
        // Nobody asked for a check.
        "" => (true, ""),
        "Directory" | "DirectoryOrCreate" => (is(|f| f.is_dir()), "a directory"),
        "File" | "FileOrCreate" => (is(|f| f.is_file()), "a file"),
        "Socket" => (is(|f| f.is_socket()), "a socket file"),
        "CharDevice" => (is(|f| f.is_char_device()), "a character device"),
        "BlockDevice" => (is(|f| f.is_block_device()), "a block device"),
        other => return Err(format!("{other:?} is an invalid volume type")),
    };
    match good {
        true => Ok(()),
        false => Err(format!(
            "hostPath type check failed: {} is not {what}",
            path.display()
        )),
    }
}

fn empty_dir(
    pod: &Pod,
    source: &EmptyDirVolumeSource,
    place: &Path,
    around: &Surroundings,
) -> io::Result<()> {
    let in_memory = match source.medium.as_deref() {
        None | Some("") => false,
        Some("Memory") => true,
        Some(other) => return Err(io::Error::other(format!("the medium {other} is unknown"))),
    };
    let is_there = match in_memory {
        true => mounts::is_mounted(place)?,
        false => place.exists(),
    };
    if is_there {
        return Ok(());
    }
    // Made next to its place: when it is there it is complete.
    let new = place.with_file_name(format!("..new-{}", uuid::Uuid::new_v4().simple()));
    let target = if in_memory { place } else { &new };
    std::fs::create_dir_all(target)?;
    if in_memory {
        // It counts as memory of the pod, so more would not help.
        let own = source.size_limit.as_ref();
        let limits = [
            own.and_then(|limit| quantity::value(&limit.0)),
            compute::pod_limits(pod).memory,
            around.allocatable.get("memory").copied(),
        ];
        let limit = limits
            .into_iter()
            .flatten()
            .filter(|limit| *limit > 0)
            .min();
        mounts::memory(target, limit.map(|limit| limit as u64))?;
    }
    let group = group(pod);
    chown(target, None, group)?;
    let mode = if group.is_some() { 0o2777 } else { 0o777 };
    std::fs::set_permissions(target, std::fs::Permissions::from_mode(mode))?;
    match in_memory {
        true => Ok(()),
        false => std::fs::rename(&new, place),
    }
}

/// Whether the files in `folder` are exactly `files`.
fn is_same(folder: &Path, files: &Files) -> bool {
    fn walk(folder: &Path, below: &str, found: &mut Vec<String>) -> io::Result<()> {
        for entry in std::fs::read_dir(folder)? {
            let entry = entry?;
            let name = format!("{below}{}", entry.file_name().to_string_lossy());
            match entry.file_type()?.is_dir() {
                true => walk(&entry.path(), &format!("{name}/"), found)?,
                false => found.push(name),
            }
        }
        Ok(())
    }
    let mut found = Vec::new();
    if walk(folder, "", &mut found).is_err() || found.len() != files.len() {
        return false;
    }
    files.iter().all(|(path, file)| {
        std::fs::read(folder.join(path)).is_ok_and(|content| content == file.content)
    })
}

/// Bring the volume at `place` to `files`.
fn write_files(place: &Path, files: &Files, group: Option<u32>) -> io::Result<()> {
    let current = std::fs::read_link(place.join(DATA)).ok();
    if current
        .as_ref()
        .is_some_and(|now| is_same(&place.join(now), files))
    {
        return Ok(());
    }
    std::fs::set_permissions(place, std::fs::Permissions::from_mode(0o755))?;
    let time = Utc::now().format("..%Y_%m_%d_%H_%M_%S.%f").to_string();
    let new = place.join(&time);
    std::fs::create_dir(&new)?;
    for (path, file) in files {
        let path = new.join(path);
        std::fs::create_dir_all(path.parent().unwrap_or(&new))?;
        std::fs::write(&path, &file.content)?;
        chown(&path, file.owner, group)?;
        // The group reads what is its own.
        let mode = file.mode | if group.is_some() { 0o440 } else { 0 };
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode))?;
    }
    for folder in folders_of(files)
        .map(|folder| new.join(folder))
        .chain([new.clone()])
    {
        chown(&folder, None, group)?;
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755))?;
    }
    // From one moment to the next all files are the new ones.
    std::fs::remove_file(place.join(NEW_DATA)).ok();
    symlink(&time, place.join(NEW_DATA))?;
    std::fs::rename(place.join(NEW_DATA), place.join(DATA))?;

    let tops: BTreeSet<&str> = files
        .keys()
        .filter_map(|path| path.split('/').next())
        .collect();
    for name in &tops {
        match symlink(Path::new(DATA).join(name), place.join(name)) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
            _ => {}
        }
    }
    // What is left of before, also of a time that was cut short.
    for entry in std::fs::read_dir(place)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if tops.contains(name.as_str()) || name == DATA || name == time {
            continue;
        }
        match entry.file_type()?.is_dir() {
            true => std::fs::remove_dir_all(entry.path())?,
            false => std::fs::remove_file(entry.path())?,
        }
    }
    Ok(())
}

/// The folders that files are in.
fn folders_of(files: &Files) -> impl Iterator<Item = PathBuf> {
    let folders = files.keys().flat_map(|path| {
        let above = Path::new(path).ancestors().skip(1);
        above
            .map(Path::to_path_buf)
            .filter(|path| !path.as_os_str().is_empty())
    });
    folders.collect::<BTreeSet<_>>().into_iter()
}
