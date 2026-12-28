// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Root filesystem assembly from OCI image layers using overlayfs.
//!
//! The layers of an image are unpacked once ([`crate::layers`]) in the form
//! overlayfs understands, and a container gets a mount that shows them with
//! a folder of its own on top.

use crate::archive::LayerArchive;
use crate::containment;
use crate::content::digest::Digest;
use crate::content::writer::Hasher;
use crate::error::{error_chain, CriError, CriResult};
use crate::files::Folder;
use crate::layers::{LayerStore, UnpackedLayer};
use crate::models::OciImage;
use crate::paths::private_dir;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs::Permissions;
use std::io::{BufRead, Read};
use std::ops::Bound;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

/// One layer may have this many bytes when it is unpacked. The compressed
/// size says little: the same byte again and again needs next to nothing.
/// Its hard links may copy as many again from the layers below.
const MAX_UNPACKED_BYTES: u64 = 64 * 1024 * 1024 * 1024;

/// Assemble the root file system of a container in `container_dir`, a
/// folder for this container alone, and return where it is.
///
/// `merged` shows the layers of the image, `upper` gets what the container
/// changes, `work` belongs to overlayfs. An image without layers has
/// nothing to stack and nothing is mounted: `merged` is then a plain, empty
/// directory. [`cleanup_rootfs`] takes all of it away again.
pub fn assemble_rootfs(
    image: &OciImage,
    layers: &LayerStore,
    container_dir: &Path,
) -> CriResult<PathBuf> {
    let unpacked = layers.prepare(image)?;
    private_dir(container_dir)?;
    let [upper, work, merged] = ["upper", "work", "merged"].map(|name| container_dir.join(name));
    for dir in [&upper, &work, &merged] {
        std::fs::create_dir_all(dir)
            .and_then(|()| std::fs::set_permissions(dir, Permissions::from_mode(0o755)))
            .map_err(|e| CriError::Rootfs(format!("failed to create {}: {}", dir.display(), e)))?;
    }

    let lower = overlay_lower_dirs(&unpacked);
    let Some(top) = lower.first() else {
        return Ok(merged);
    };
    // The top folder of an overlay has the owner and mode of the upper one.
    let top = std::fs::metadata(top)?;
    std::os::unix::fs::chown(&upper, Some(top.uid()), Some(top.gid()))?;
    std::fs::set_permissions(&upper, Permissions::from_mode(top.mode() & 0o7777))?;
    mount_overlay(&overlay_options(&lower, &upper, &work), &upper, &merged)?;
    Ok(merged)
}

#[cfg(target_os = "linux")]
fn mount_overlay(options: &str, upper: &Path, merged: &Path) -> CriResult<()> {
    use nix::errno::Errno;
    use nix::sys::statfs::{statfs, OVERLAYFS_SUPER_MAGIC};

    // The kernel takes one page and cuts off the rest.
    let page = 4096;
    if options.len() >= page {
        return Err(CriError::Rootfs(format!(
            "the names of the layers take {} bytes, a mount has room for {page}: \
             the image has too many layers for a state folder with a name this long",
            options.len()
        )));
    }
    nix::mount::mount(
        Some("overlay"),
        merged,
        Some("overlay"),
        nix::mount::MsFlags::empty(),
        Some(options),
    )
    .map_err(|errno| {
        let on_overlay =
            statfs(upper).is_ok_and(|fs| fs.filesystem_type() == OVERLAYFS_SUPER_MAGIC);
        let hint = match errno {
            Errno::EPERM => ": mounting needs root",
            Errno::ENODEV => ": this kernel has no overlayfs",
            Errno::EINVAL if on_overlay => {
                ": the state folder is on an overlayfs itself, which cannot hold another; \
                 give it a volume of its own"
            }
            _ => "",
        };
        CriError::Rootfs(format!("overlayfs mount failed: {errno}{hint}"))
    })
}

#[cfg(not(target_os = "linux"))]
fn mount_overlay(_options: &str, _upper: &Path, _merged: &Path) -> CriResult<()> {
    Err(CriError::Rootfs("containers need Linux".into()))
}

/// The lower directories for the overlay mount, topmost layer first.
/// overlayfs stacks `lowerdir=a:b:c` with `a` on top, image layers are
/// listed base first. A layer that hides all others ends the list: at the
/// top folder overlayfs shows every layer it gets.
pub(crate) fn overlay_lower_dirs(layers: &[UnpackedLayer]) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for layer in layers.iter().rev() {
        dirs.push(layer.folder.clone());
        if layer.hides_lower {
            break;
        }
    }
    dirs
}

/// The option string for mounting an overlay of `lower_dirs` (topmost
/// first) with a writable `upper` layer and its `work` directory.
fn overlay_options(lower_dirs: &[PathBuf], upper: &Path, work: &Path) -> String {
    let lower: Vec<String> = lower_dirs
        .iter()
        .map(|dir| dir.display().to_string())
        .collect();
    format!(
        "lowerdir={},upperdir={},workdir={}",
        lower.join(":"),
        upper.display(),
        work.display()
    )
}

/// What came out of a layer besides the files in its folder: notes about
/// folders of the layer, which are worked off when all of it is unpacked.
///
/// They are in the order of the paths, so what is noted below a folder comes
/// right after it. This is the order of [`Path`], name by name; as texts,
/// `a-b` would stand between `a` and `a/b`. To note something, to look for it
/// or to forget it costs a search in a tree, which grows with the logarithm
/// of the number of folders. Nothing goes through all of them.
#[derive(Debug, Default)]
pub(crate) struct Unpacked {
    folders: BTreeMap<Box<Path>, Notes>,
    /// The bytes that hard links have copied from layers below.
    copied: u64,
}

/// What is noted about one folder.
#[derive(Debug, Default)]
struct Notes {
    /// Entries of it that are deleted from lower layers.
    whiteouts: BTreeSet<Box<OsStr>>,
    /// Nothing of it in lower layers is left.
    opaque: bool,
    /// Its time of change, which every entry that is made in it changes
    /// again. A folder that is listed more than once has the first one.
    time: Option<u64>,
}

impl Unpacked {
    /// The notes about `folder`, to add something.
    fn about(&mut self, folder: PathBuf) -> &mut Notes {
        self.folders.entry(folder.into()).or_default()
    }

    /// What was at `place` is gone, with everything in it, and something else
    /// is made there. The notes were for what was there, so they go too.
    ///
    /// That `place` itself is deleted from lower layers stays noted: it
    /// counts for whatever has the name in the end.
    fn forget(&mut self, place: &Path) {
        let first_of_them = |folders: &BTreeMap<Box<Path>, Notes>| {
            let from_place = (Bound::Included(place), Bound::Unbounded);
            let (folder, _) = folders.range::<Path, _>(from_place).next()?;
            folder.starts_with(place).then(|| folder.clone())
        };
        while let Some(folder) = first_of_them(&self.folders) {
            self.folders.remove(&folder);
        }
    }

    /// Whether the layer says that lower layers have nothing at `path` that
    /// is still there: it deletes that entry or a folder it is in.
    fn deletes(&self, path: &Path) -> bool {
        let is_deleted = |entry: &Path| {
            let (folder, name) = (entry.parent()?, entry.file_name()?);
            Some(self.folders.get(folder)?.whiteouts.contains(name))
        };
        path.ancestors().any(|entry| {
            let is_opaque = self.folders.get(entry).is_some_and(|notes| notes.opaque);
            is_opaque || is_deleted(entry).unwrap_or(false)
        })
    }
}

/// Unpack a layer for overlayfs into the new folder `target`. `lower` are
/// the layers below it, topmost first. The layer has to have the digest
/// `diff_id` when it is uncompressed.
///
/// Files, folders, links, devices and fifos get the owner, the mode with
/// setuid, setgid and sticky bit, the time and the extended attributes they
/// have in the image, among them the capabilities of a file. This needs
/// root. What the layer deletes from lower ones is marked the way overlayfs
/// marks it (`Documentation/filesystems/overlayfs.rst`): a character device
/// 0/0 for an entry, `trusted.overlay.opaque` for a folder.
///
/// Returns whether the layer hides everything below it.
pub(crate) fn unpack_layer(
    archive: &Path,
    target: &Path,
    lower: &[PathBuf],
    diff_id: &Digest,
) -> CriResult<bool> {
    let mut archive = LayerArchive::new(MeasuredReader {
        inner: open_layer(archive)?,
        hasher: Hasher::new(diff_id.algorithm()),
        read: 0,
    });
    let unpacked = unpack_members(&mut archive, target, lower, true)?;

    // `tar` stops at the end of the archive. What follows is part of the
    // digest, and an error of the decompression can still be in it.
    let mut rest = archive.into_inner();
    std::io::copy(&mut rest, &mut std::io::sink())
        .map_err(|e| CriError::Rootfs(format!("layer read failed: {}", e)))?;
    let actual = rest.hasher.finalize(diff_id.algorithm());
    if actual != *diff_id {
        return Err(CriError::Rootfs(format!(
            "its content has the diff_id {actual}, the image says {diff_id}"
        )));
    }

    finish_layer(&target.canonicalize()?, &unpacked)
}

/// Do what was noted while the members of a layer were unpacked: mark what
/// the layer deletes so that overlayfs sees it, and give its folders their
/// time. The layer's own entries count more than its whiteouts, in whatever
/// order they came.
///
/// Every folder is opened from `layer_root`, the top of the layer, without
/// following a link, and worked in through its descriptor. So nothing is
/// done outside of the layer, whatever has the noted name by now.
///
/// Returns whether the layer hides everything below it.
fn finish_layer(layer_root: &Path, unpacked: &Unpacked) -> CriResult<bool> {
    let top = Folder::open(layer_root)?;
    let failed = |path: &Path, e: std::io::Error| {
        let name = shown(path.strip_prefix(layer_root).unwrap_or(path));
        CriError::Rootfs(format!("{name} of the layer cannot be marked: {e}"))
    };
    for (path, notes) in &unpacked.folders {
        let entry = |name: &OsStr| path.join(name);
        let folder = path
            .strip_prefix(layer_root)
            .map_err(std::io::Error::other)
            .and_then(|name| top.below(name))
            .map_err(|e| match notes.whiteouts.first() {
                Some(name) => failed(&entry(name), e),
                None => failed(path, e),
            })?;
        for name in &notes.whiteouts {
            delete(&folder, name).map_err(|e| failed(&entry(name), e))?;
        }
        if notes.opaque {
            mark(&folder).map_err(|e| failed(path, e))?;
        }
        // Last of all: nothing is made in this folder any more.
        if let Some(time) = notes.time {
            folder.set_time(time).map_err(|e| failed(path, e))?;
        }
    }
    let top = unpacked.folders.get(layer_root);
    Ok(top.is_some_and(|notes| notes.opaque))
}

/// Mark that the entry `name` of lower layers is deleted from `folder`.
fn delete(folder: &Folder, name: &OsStr) -> std::io::Result<()> {
    match folder.kind_of(name)? {
        // Deleted and made again: the new folder has only its own content.
        Some(kind) if kind.is_dir() => mark(&folder.below(Path::new(name))?),
        Some(_) => Ok(()),
        None => folder.make_whiteout(name),
    }
}

/// Mark that nothing of `folder` in lower layers is left.
fn mark(folder: &Folder) -> std::io::Result<()> {
    folder.set_attribute(OPAQUE, b"y")
}

const OPAQUE: &str = "trusted.overlay.opaque";

fn is_opaque(folder: &Path) -> bool {
    matches!(xattr::get(folder, OPAQUE), Ok(Some(value)) if value == b"y")
}

/// Open a layer blob. It is seen from its first bytes whether it is
/// compressed; gzip and zstd both can consist of several pieces.
fn open_layer(path: &Path) -> CriResult<Box<dyn Read>> {
    let file = std::fs::File::open(path)
        .map_err(|e| CriError::Rootfs(format!("cannot open layer: {}", e)))?;
    let mut reader = std::io::BufReader::with_capacity(128 * 1024, file);
    let start = reader
        .fill_buf()
        .map_err(|e| CriError::Rootfs(format!("layer read failed: {}", e)))?;
    if start.starts_with(&[0x1f, 0x8b]) {
        Ok(Box::new(flate2::bufread::MultiGzDecoder::new(reader)))
    } else if start.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        let decoder = zstd::stream::read::Decoder::with_buffer(reader)
            .map_err(|e| CriError::Rootfs(format!("layer read failed: {}", e)))?;
        Ok(Box::new(decoder))
    } else {
        Ok(Box::new(reader))
    }
}

/// Reads a layer, takes its digest on the way, and stops at a limit.
struct MeasuredReader<R> {
    inner: R,
    hasher: Hasher,
    read: u64,
}

impl<R: Read> Read for MeasuredReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.hasher.update(&buf[..n]);
        self.read += n as u64;
        if self.read > MAX_UNPACKED_BYTES {
            return Err(std::io::Error::other(format!(
                "the layer has more than {MAX_UNPACKED_BYTES} bytes"
            )));
        }
        Ok(n)
    }
}

/// Unpack the members of a layer into a directory.
///
/// Whiteout semantics (image-spec, layer.md, "Whiteouts"):
///  - `.wh.<name>`        — delete file/dir `<name>` from lower layers
///  - `.wh..wh..opq`     — opaque whiteout: ignore all lower-layer contents for this dir
///
/// Both concern lower layers only, so they are returned and nothing in
/// `target_dir` is deleted for them.
///
/// A folder that members are in without being one itself gets the owner and
/// mode it has in the layers `lower` (topmost first). Owners are only kept
/// with `keep_owner`, which needs root.
///
/// # Containment
///
/// A layer is untrusted input: nothing in it may create, change or delete a
/// path outside `target_dir`. A member that would do so makes the extraction
/// fail with an error that names the member. It is not skipped: skipping
/// would produce a root filesystem that silently differs from the image, and
/// a layer that tries to leave its directory is malformed or worse either
/// way, so the image is refused as a whole.
///
/// A `/` at the start of a name means the top of the layer: some tools write
/// names that way, and it is what the name means in the container.
///
/// Refused are:
///  - a member name with a `..` component. Names are not normalised, so
///    `a/../b` is refused as well;
///  - a member whose directory is, after resolving symlinks, not inside
///    `target_dir` (a symlink that an earlier member pointed elsewhere), or
///    cannot be resolved at all;
///  - a hard link whose link name has a `..`, or whose folder does not
///    resolve to a path inside `target_dir`;
///  - a whiteout whose name after `.wh.` is empty, `.` or `..`: it would
///    remove its own directory or the parent of it.
///
/// A symlink member is stored as it is, wherever it points; it is only
/// never followed out of `target_dir`. A whiteout removes the entry it
/// names, never what a symlink of that name points to. A hard link to a
/// symlink is another name of the symlink.
///
/// Files, directories and symlinks are written by [`tar::Entry::unpack_in`],
/// which checks again where it writes to; the checks for member names, hard
/// links and whiteouts are those of `crate::containment`, which
/// `diff::walking_differ` uses as well. What is noted for the end of the
/// layer is done by [`finish_layer`]. As in the `tar` crate, a process that
/// changes `target_dir` while a layer is being extracted is not defended
/// against.
fn unpack_members<R: Read>(
    archive: &mut LayerArchive<R>,
    target_dir: &Path,
    lower: &[PathBuf],
    keep_owner: bool,
) -> CriResult<Unpacked> {
    archive.tar.set_preserve_permissions(true);
    archive.tar.set_preserve_ownerships(keep_owner);
    // Not every attribute in an archive is one of the image: see `attributes`.
    archive.tar.set_unpack_xattrs(false);

    // Every containment check below compares resolved paths with this one.
    let layer_root = std::fs::create_dir_all(target_dir)
        .and_then(|()| target_dir.canonicalize())
        .map_err(|e| {
            CriError::Rootfs(format!(
                "cannot resolve layer directory {}: {}",
                target_dir.display(),
                e
            ))
        })?;
    let layer_root = layer_root.as_path();
    let top = lower.first().and_then(|dir| std::fs::metadata(dir).ok());
    set_attributes(layer_root, top.as_ref(), keep_owner)?;

    let mut unpacked = Unpacked::default();
    for entry in archive
        .entries()
        .map_err(|e| CriError::Rootfs(format!("layer read failed: {}", e)))?
    {
        let mut entry = entry.map_err(|e| CriError::Rootfs(format!("layer entry error: {}", e)))?;

        let given = entry
            .path()
            .map_err(|e| CriError::Rootfs(format!("entry path error: {}", e)))?
            .to_path_buf();
        let entry_path = below_the_top(&given).to_path_buf();

        containment::check_member_name(&entry_path).map_err(|why| rejected(&given, why))?;
        let kind = entry.header().entry_type();
        let time = entry.header().mtime().unwrap_or(0);

        // The top folder itself: `./`.
        let Some(file_name) = entry_path.file_name() else {
            if kind.is_dir() {
                set_owner_and_mode(layer_root, entry.header(), keep_owner)
                    .map_err(|e| failed(&entry_path, e))?;
                let notes = unpacked.about(layer_root.to_path_buf());
                notes.time.get_or_insert(time);
            }
            continue;
        };

        if file_name.as_bytes() == b".wh..wh..opq" {
            // Opaque whiteout: nothing of this folder in lower layers is left.
            let dir = create_parents(layer_root, &entry_path, lower, keep_owner)?;
            unpacked.about(dir).opaque = true;
            continue;
        }

        if let Some(whiteout_name) = file_name.as_bytes().strip_prefix(b".wh.") {
            // Whiteout: the named file/dir is deleted from lower layers.
            containment::check_whiteout_name(&String::from_utf8_lossy(whiteout_name))
                .map_err(|why| rejected(&entry_path, why))?;
            let dir = create_parents(layer_root, &entry_path, lower, keep_owner)?;
            let name = OsStr::from_bytes(whiteout_name);
            unpacked.about(dir).whiteouts.insert(name.into());
            continue;
        }

        let dir = create_parents(layer_root, &entry_path, lower, keep_owner)?;
        let place = dir.join(file_name);
        // A later member replaces an earlier one of the same name. Only a
        // folder stays a folder and keeps what is in it.
        if let Ok(there) = std::fs::symlink_metadata(&place) {
            if !(there.is_dir() && kind.is_dir()) {
                containment::remove_entry(&place);
                unpacked.forget(&place);
            }
        }
        if kind.is_hard_link() {
            let target = entry
                .link_name()
                .map_err(|e| failed(&entry_path, e))?
                .ok_or_else(|| rejected(&entry_path, "a hard link has to name an entry"))?;
            let target = below_the_top(&target);
            hard_link(layer_root, target, &place, &mut unpacked, lower, keep_owner)
                .map_err(|why| rejected(&entry_path, why))?;
            // It has what the entry has: owner, mode, time, attributes.
            continue;
        }
        let attributes = attributes(&mut entry).map_err(|e| failed(&entry_path, e))?;

        // `tar` would write a device or fifo as a file.
        if kind.is_fifo() || kind.is_character_special() || kind.is_block_special() {
            make_special(&place, entry.header(), keep_owner)
                .and_then(|()| set_time(&place, time))
                .map_err(|e| failed(&entry_path, e))?;
        } else {
            // Anything else is unpacked below `layer_root`. `unpack_in`
            // refuses to follow a symlink out of `layer_root`.
            match entry.unpack_in(layer_root) {
                Ok(true) => {}
                // `unpack_in` reports a member it skipped for its name this way.
                Ok(false) => {
                    return Err(rejected(
                        &entry_path,
                        "it would be unpacked outside the layer directory",
                    ));
                }
                Err(e) => return Err(failed(&entry_path, e)),
            }
        }
        // After the owner, because a change of owner takes capabilities away.
        if !kind.is_symlink() {
            for (name, value) in attributes {
                xattr::set(&place, &name, &value).map_err(|e| {
                    let why = format!("the attribute {name:?} cannot be set: {e}");
                    failed(&entry_path, std::io::Error::new(e.kind(), why))
                })?;
            }
        }
        if kind.is_dir() {
            unpacked.about(place).time.get_or_insert(time);
        }
    }

    Ok(unpacked)
}

/// A name in an archive as a path below the top of the layer.
fn below_the_top(name: &Path) -> &Path {
    name.strip_prefix("/").unwrap_or(name)
}

/// Make `place` another name of the entry `target` of the layer. A link is
/// not followed: both are names of the link then.
///
/// If only a layer below has the entry, `place` gets a copy. That is what
/// the container would see: overlayfs copies an entry before it gets another
/// name. The archive says nothing about how large that is, so it is counted.
fn hard_link(
    layer_root: &Path,
    target: &Path,
    place: &Path,
    unpacked: &mut Unpacked,
    lower: &[PathBuf],
    keep_owner: bool,
) -> Result<(), String> {
    let refused =
        |why: &dyn std::fmt::Display| format!("the hard link to {}: {why}", shown(target));
    containment::check_member_name(target).map_err(|why| refused(&why))?;
    let dir = containment::member_dir(layer_root, target).map_err(|why| refused(&why))?;
    let name = target
        .file_name()
        .ok_or_else(|| refused(&"it names no entry"))?;
    let source = dir.path().join(name);
    match std::fs::symlink_metadata(&source) {
        Ok(meta) if meta.is_dir() => Err(refused(&"a folder has one name")),
        Ok(_) => std::fs::hard_link(&source, place).map_err(|e| refused(&e)),
        Err(_) => {
            let below = source.strip_prefix(layer_root).unwrap_or(target);
            match shown_below(lower, below) {
                Some((from, meta)) if !meta.is_dir() && !unpacked.deletes(&source) => {
                    // The holes of a file count as well: a copy fills them.
                    unpacked.copied = unpacked.copied.saturating_add(meta.len());
                    if unpacked.copied > MAX_UNPACKED_BYTES {
                        return Err(refused(&format_args!(
                            "the layer copies more than {MAX_UNPACKED_BYTES} bytes \
                             from the layers below"
                        )));
                    }
                    copy_entry(&from, &meta, place, keep_owner).map_err(|e| refused(&e))
                }
                _ => Err(refused(&"there is no such entry, nor in a layer below")),
            }
        }
    }
}

/// Make `to` a copy of `from`, an entry of a layer that is unpacked already,
/// with everything it has.
fn copy_entry(
    from: &Path,
    meta: &std::fs::Metadata,
    to: &Path,
    keep_owner: bool,
) -> std::io::Result<()> {
    use nix::sys::stat::{utimensat, UtimensatFlags};
    use nix::sys::time::TimeSpec;
    let kind = meta.file_type();
    if kind.is_symlink() {
        std::os::unix::fs::symlink(std::fs::read_link(from)?, to)?;
    } else if kind.is_file() {
        std::fs::copy(from, to)?;
    } else {
        make_node_like(to, meta)?;
    }
    if keep_owner {
        std::os::unix::fs::lchown(to, Some(meta.uid()), Some(meta.gid()))?;
    }
    if !kind.is_symlink() {
        std::fs::set_permissions(to, Permissions::from_mode(meta.mode() & 0o7777))?;
        // After the owner, because a change of owner takes capabilities away.
        for name in xattr::list(from)? {
            if let (true, Some(value)) = (is_kept(name.as_bytes()), xattr::get(from, &name)?) {
                xattr::set(to, &name, &value)?;
            }
        }
    }
    let time = TimeSpec::new(meta.mtime() as _, meta.mtime_nsec() as _);
    utimensat(
        nix::fcntl::AT_FDCWD,
        to,
        &time,
        &time,
        UtimensatFlags::NoFollowSymlink,
    )?;
    Ok(())
}

/// Create the folders that `member` is in and that the layer does not have
/// yet, with the owner and mode they have in the layers below. Returns where
/// the folder is that `member` is an entry of.
fn create_parents(
    layer_root: &Path,
    member: &Path,
    lower: &[PathBuf],
    keep_owner: bool,
) -> CriResult<PathBuf> {
    let dir = containment::member_dir(layer_root, member).map_err(|why| rejected(member, why))?;
    if dir.exists() {
        return Ok(dir.existing);
    }
    let mut folder = dir.existing;
    let there = folder.strip_prefix(layer_root).unwrap_or(Path::new(""));
    let shown = folders_below(lower, &there.join(dir.missing));
    let mut shown = shown.iter().skip(there.iter().count());
    for name in dir.missing {
        folder.push(name);
        std::fs::create_dir(&folder).map_err(|e| failed(member, e))?;
        set_attributes(&folder, shown.next(), keep_owner)?;
    }
    Ok(folder)
}

/// The folder `name` as the layers `lower` (topmost first) show it, after
/// the folders it is in, from the top down. The list ends early where they
/// show no folder. Each layer is gone through once for all of them.
fn folders_below(lower: &[PathBuf], name: &Path) -> Vec<std::fs::Metadata> {
    let mut shown = Vec::new();
    for layer in lower {
        let mut path = layer.clone();
        let mut hidden_below = false;
        for (depth, part) in name.iter().enumerate() {
            path.push(part);
            match std::fs::symlink_metadata(&path) {
                Ok(meta) if meta.is_dir() => {
                    hidden_below |= is_opaque(&path);
                    if depth == shown.len() {
                        shown.push(meta);
                    }
                }
                // Deleted here, or something else than a folder.
                Ok(_) => return shown,
                Err(_) if hidden_below => return shown,
                Err(_) => break,
            }
        }
        if shown.len() == name.iter().count() {
            break;
        }
    }
    shown
}

/// Where the entry `name` is that the layers `lower` (topmost first) show,
/// and what it is; `None` if they show none. Links are not followed.
fn shown_below(lower: &[PathBuf], name: &Path) -> Option<(PathBuf, std::fs::Metadata)> {
    let mut parts = Vec::new();
    for part in name.components() {
        let Component::Normal(part) = part else {
            return None;
        };
        parts.push(part);
    }
    let last = parts.pop()?;
    'layers: for layer in lower {
        let mut path = layer.clone();
        let mut hidden_below = false;
        for part in &parts {
            path.push(part);
            match std::fs::symlink_metadata(&path) {
                Ok(meta) if meta.is_dir() => hidden_below |= is_opaque(&path),
                // Deleted here, or something else than a folder.
                Ok(_) => return None,
                Err(_) if hidden_below => return None,
                Err(_) => continue 'layers,
            }
        }
        path.push(last);
        match std::fs::symlink_metadata(&path) {
            Ok(meta) if is_whiteout(&meta) => return None,
            Ok(meta) => return Some((path, meta)),
            Err(_) if hidden_below => return None,
            Err(_) => {}
        }
    }
    None
}

fn is_whiteout(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::FileTypeExt;
    meta.file_type().is_char_device() && meta.rdev() == 0
}

/// Give `folder` the owner and mode of `like`, or those of an ordinary
/// folder of root.
fn set_attributes(
    folder: &Path,
    like: Option<&std::fs::Metadata>,
    keep_owner: bool,
) -> CriResult<()> {
    let (mode, uid, gid) = like.map_or((0o755, 0, 0), |m| (m.mode() & 0o7777, m.uid(), m.gid()));
    if keep_owner {
        std::os::unix::fs::chown(folder, Some(uid), Some(gid))?;
    }
    std::fs::set_permissions(folder, Permissions::from_mode(mode))?;
    Ok(())
}

/// Whether an extended attribute belongs to the image.
///
/// `trusted.*` is where overlayfs keeps its own notes, and the labels of
/// security modules are those of the computer the image was made on. They
/// are left out.
fn is_kept(attribute: &[u8]) -> bool {
    attribute == b"security.capability"
        || attribute.starts_with(b"user.")
        || attribute.starts_with(b"system.posix_acl_")
}

/// The extended attributes of a member that belong to the image.
fn attributes<R: Read>(entry: &mut tar::Entry<'_, R>) -> std::io::Result<Vec<(OsString, Vec<u8>)>> {
    let mut kept = Vec::new();
    let Some(extensions) = entry.pax_extensions()? else {
        return Ok(kept);
    };
    for extension in extensions {
        let extension = extension?;
        let Some(name) = extension.key_bytes().strip_prefix(b"SCHILY.xattr.") else {
            continue;
        };
        if is_kept(name) {
            kept.push((
                OsString::from_vec(name.to_vec()),
                extension.value_bytes().to_vec(),
            ));
        } else {
            tracing::debug!(
                "attribute {:?} of a layer is left out",
                String::from_utf8_lossy(name)
            );
        }
    }
    Ok(kept)
}

/// Make the device or fifo that `header` describes.
fn make_special(path: &Path, header: &tar::Header, keep_owner: bool) -> std::io::Result<()> {
    let kind = header.entry_type();
    let (major, minor) = if kind.is_fifo() {
        (0, 0)
    } else {
        (
            header.device_major()?.unwrap_or(0),
            header.device_minor()?.unwrap_or(0),
        )
    };
    make_node(path, kind, major, minor, 0o600)?;
    set_owner_and_mode(path, header, keep_owner)
}

#[cfg(target_os = "linux")]
fn make_node(
    path: &Path,
    kind: tar::EntryType,
    major: u32,
    minor: u32,
    mode: u32,
) -> std::io::Result<()> {
    use nix::sys::stat::{makedev, mknod, Mode, SFlag};
    let kind = match kind {
        tar::EntryType::Char => SFlag::S_IFCHR,
        tar::EntryType::Block => SFlag::S_IFBLK,
        _ => SFlag::S_IFIFO,
    };
    let device = makedev(major.into(), minor.into());
    mknod(path, kind, Mode::from_bits_truncate(mode), device)?;
    Ok(())
}

/// Make a device or fifo like the one `like` describes.
#[cfg(target_os = "linux")]
fn make_node_like(path: &Path, like: &std::fs::Metadata) -> std::io::Result<()> {
    use nix::sys::stat::{mknod, Mode, SFlag};
    let kind = SFlag::from_bits_truncate(like.mode() & SFlag::S_IFMT.bits());
    mknod(path, kind, Mode::S_IRUSR | Mode::S_IWUSR, like.rdev())?;
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn make_node_like(_path: &Path, _like: &std::fs::Metadata) -> std::io::Result<()> {
    Err(std::io::Error::other("containers need Linux"))
}

#[cfg(not(target_os = "linux"))]
fn make_node(
    _path: &Path,
    _kind: tar::EntryType,
    _major: u32,
    _minor: u32,
    _mode: u32,
) -> std::io::Result<()> {
    Err(std::io::Error::other("containers need Linux"))
}

fn set_owner_and_mode(path: &Path, header: &tar::Header, keep_owner: bool) -> std::io::Result<()> {
    if keep_owner {
        let id = |id: u64| u32::try_from(id).map_err(std::io::Error::other);
        std::os::unix::fs::lchown(path, Some(id(header.uid()?)?), Some(id(header.gid()?)?))?;
    }
    std::fs::set_permissions(path, Permissions::from_mode(header.mode()? & 0o7777))
}

fn set_time(path: &Path, seconds: u64) -> std::io::Result<()> {
    use nix::sys::stat::{utimensat, UtimensatFlags};
    use nix::sys::time::{TimeSpec, TimeValLike};
    let time = TimeSpec::seconds(i64::try_from(seconds).unwrap_or(0));
    utimensat(
        nix::fcntl::AT_FDCWD,
        path,
        &time,
        &time,
        UtimensatFlags::NoFollowSymlink,
    )?;
    Ok(())
}

/// The error for a layer member that is refused.
fn rejected(member: &Path, why: impl std::fmt::Display) -> CriError {
    CriError::Rootfs(format!("layer member {} rejected: {}", shown(member), why))
}

/// The error for a layer member that cannot be unpacked.
fn failed(member: &Path, e: std::io::Error) -> CriError {
    let member = shown(member);
    let mut why = error_chain(&e);
    // `tar` names the member again, twice, and what a link leads to.
    if why.len() > 4 * LONGEST_PATH {
        why = format!("{}: it or what it leads to is no path", e.kind());
    }
    CriError::Rootfs(format!("layer extraction failed for {member}: {why}"))
}

/// Linux takes no longer path. A name in a layer can have a mebibyte.
const LONGEST_PATH: usize = 4096;

/// A name as it stands in an error: of one that is too long for a path only
/// the beginning.
fn shown(name: &Path) -> String {
    let bytes = name.as_os_str().as_bytes();
    if bytes.len() <= LONGEST_PATH {
        return format!("{name:?}");
    }
    let begin = OsStr::from_bytes(&bytes[..100]);
    format!(
        "the name of {} bytes that begins with {begin:?}",
        bytes.len()
    )
}

/// Unmount the root file system in `container_dir` and remove the folder
/// with everything in it.
pub fn cleanup_rootfs(container_dir: &Path) -> CriResult<()> {
    unmount(&container_dir.join("merged"))?;
    // Deleting goes into whatever is mounted, such as the folder of a volume.
    if let Some(mount) = mount_below(container_dir)? {
        return Err(CriError::Rootfs(format!(
            "{} is not removed: something is mounted at {mount}",
            container_dir.display()
        )));
    }
    match std::fs::remove_dir_all(container_dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(CriError::Rootfs(format!("cleanup failed: {}", e)))
        }
        _ => Ok(()),
    }
}

/// The folders of layers that the root file systems in `containers` are made
/// of, as they were named when they were mounted.
#[cfg(target_os = "linux")]
pub(crate) fn layers_in_use(containers: &Path) -> CriResult<Vec<PathBuf>> {
    let mut used = Vec::new();
    for line in std::fs::read_to_string("/proc/self/mountinfo")?.lines() {
        // `… <place> … - <type> <source> <options>`
        let Some((mount, kind)) = line.split_once(" - ") else {
            continue;
        };
        let place = mount.split(' ').nth(4).unwrap_or_default();
        if !kind.starts_with("overlay ") || !Path::new(place).starts_with(containers) {
            continue;
        }
        let options = kind.rsplit(' ').next().unwrap_or_default();
        for option in options.split(',') {
            let lower = option.strip_prefix("lowerdir=");
            if let Some(lower) = lower.or_else(|| option.strip_prefix("lowerdir+=")) {
                used.extend(lower.split(':').map(PathBuf::from));
            }
        }
    }
    Ok(used)
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn layers_in_use(_containers: &Path) -> CriResult<Vec<PathBuf>> {
    Ok(vec![])
}

/// A place in `dir` where something is mounted.
#[cfg(target_os = "linux")]
fn mount_below(dir: &Path) -> CriResult<Option<String>> {
    let dir = match std::fs::canonicalize(dir) {
        Ok(dir) => dir,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let mounts = std::fs::read_to_string("/proc/self/mountinfo")?;
    // The fifth field, with spaces and the like as `\040`.
    let places = mounts.lines().filter_map(|line| line.split(' ').nth(4));
    Ok(places
        .map(|place| {
            place
                .replace("\\040", " ")
                .replace("\\011", "\t")
                .replace("\\012", "\n")
                .replace("\\134", "\\")
        })
        .find(|place| Path::new(place).starts_with(&dir)))
}

#[cfg(not(target_os = "linux"))]
fn mount_below(_dir: &Path) -> CriResult<Option<String>> {
    Ok(None)
}

/// The bytes that the files below `dir` take on the disk, and how many
/// files and folders there are.
pub(crate) fn usage(dir: &Path) -> CriResult<(u64, u64)> {
    let (mut bytes, mut files) = (0, 0);
    let mut folders = vec![dir.to_path_buf()];
    while let Some(folder) = folders.pop() {
        let entries = match std::fs::read_dir(&folder) {
            // The container goes on while this looks around.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            entries => entries?,
        };
        for entry in entries {
            let entry = entry?;
            let Ok(meta) = std::fs::symlink_metadata(entry.path()) else {
                continue;
            };
            bytes += meta.blocks() * 512;
            files += 1;
            if meta.is_dir() {
                folders.push(entry.path());
            }
        }
    }
    Ok((bytes, files))
}

/// Unmount `merged` if something is mounted there.
#[cfg(target_os = "linux")]
pub(crate) fn unmount(merged: &Path) -> CriResult<()> {
    use nix::errno::Errno;
    use nix::mount::{umount2, MntFlags};
    loop {
        match umount2(merged, MntFlags::UMOUNT_NOFOLLOW) {
            // There could be another one below.
            Ok(()) => {}
            // Nothing is mounted there; without root nothing can be.
            Err(Errno::EINVAL | Errno::ENOENT | Errno::EPERM) => return Ok(()),
            // Somebody is in there, such as a shell that looks around. The
            // mount goes away for everybody else now and for them later.
            Err(Errno::EBUSY) => {
                umount2(merged, MntFlags::UMOUNT_NOFOLLOW | MntFlags::MNT_DETACH)
                    .map_err(|e| unmount_failed(merged, e))?;
            }
            Err(e) => return Err(unmount_failed(merged, e)),
        }
    }
}

#[cfg(target_os = "linux")]
fn unmount_failed(merged: &Path, e: nix::errno::Errno) -> CriError {
    CriError::Rootfs(format!("{} cannot be unmounted: {e}", merged.display()))
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn unmount(_merged: &Path) -> CriResult<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{ImageConfig, OciImage, OciLayer};
    use crate::paths;
    use chrono::Utc;
    use std::collections::BTreeMap;
    use std::os::unix::fs::MetadataExt;

    fn make_empty_image() -> OciImage {
        OciImage {
            reference: "test:latest".into(),
            digest: "sha256:empty".into(),
            manifest_digest: None,
            layers: vec![],
            config: ImageConfig::default(),
            size_bytes: 0,
            pulled_at: Utc::now(),
        }
    }

    #[test]
    fn test_container_root_path() {
        let _root = crate::paths::tests::lock_root_env();
        let path = paths::container_dir("test123").join("merged");
        assert!(path.to_string_lossy().contains("test123"));
    }

    #[test]
    fn test_container_root_path_structure() {
        // Default root is /var/lib/cave when no override is set.
        let _root = crate::paths::tests::lock_root_env();
        let prev = std::env::var("CAVE_ROOT_DIR").ok();
        std::env::remove_var("CAVE_ROOT_DIR");
        let path = paths::container_dir("abc");
        assert!(path.starts_with("/var/lib/cave/containers"));
        if let Some(v) = prev {
            std::env::set_var("CAVE_ROOT_DIR", v);
        }
    }

    /// The state of one test: a store for layers and a container's folder.
    fn scene() -> (tempfile::TempDir, LayerStore, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let store = LayerStore::new(dir.path().to_path_buf());
        let container = dir.path().join("containers").join("c1");
        (dir, store, container)
    }

    #[test]
    fn test_assemble_rootfs_empty_layers_creates_dirs() {
        let (_dir, store, container) = scene();
        let rootfs = assemble_rootfs(&make_empty_image(), &store, &container).unwrap();
        assert_eq!(rootfs, container.join("merged"));
        for name in ["merged", "upper", "work"] {
            assert!(container.join(name).is_dir(), "{name}");
        }
        cleanup_rootfs(&container).unwrap();
    }

    /// A layer that is not there cannot be left out: the container would
    /// run in something else than its image.
    #[test]
    fn test_assemble_rootfs_layer_without_local_path() {
        let (_dir, store, container) = scene();
        let mut image = make_empty_image();
        image.config.diff_ids = vec![format!("sha256:{}", "a".repeat(64))];
        image.layers.push(OciLayer {
            digest: "sha256:abc".into(),
            size: 100,
            media_type: "application/vnd.oci.image.layer.v1.tar+gzip".into(),
            local_path: None, // no local file
        });
        match assemble_rootfs(&image, &store, &container) {
            Err(CriError::Rootfs(why)) => assert!(why.contains("not been pulled"), "{why}"),
            other => panic!("unexpected result: {other:?}"),
        }
    }

    impl Unpacked {
        /// The entries of lower layers that are deleted.
        fn whiteouts(&self) -> Vec<PathBuf> {
            let mut found = Vec::new();
            for (folder, notes) in &self.folders {
                found.extend(notes.whiteouts.iter().map(|name| folder.join(&**name)));
            }
            found
        }

        /// The folders of which nothing is left in lower layers.
        fn opaque(&self) -> Vec<PathBuf> {
            let folders = self.folders.iter().filter(|(_, notes)| notes.opaque);
            folders.map(|(folder, _)| folder.to_path_buf()).collect()
        }
    }

    /// The members of `archive` go to `target` the way they do for a
    /// container, only that the owner is whoever runs the test.
    fn extract_layer(archive: &Path, target: &Path) -> CriResult<Unpacked> {
        let mut contents = LayerArchive::new(open_layer(archive)?);
        unpack_members(&mut contents, target, &[], false)
    }

    #[test]
    fn test_extract_layer_nonexistent_archive() {
        let target = std::env::temp_dir().join("cave-test-extract");
        std::fs::create_dir_all(&target).ok();
        let result = extract_layer(Path::new("/nonexistent/layer.tar.gz"), &target);
        assert!(result.is_err());
        match result.unwrap_err() {
            crate::error::CriError::Rootfs(msg) => assert!(msg.contains("cannot open layer")),
            e => panic!("wrong error: {:?}", e),
        }
    }

    #[test]
    fn test_extract_layer_corrupted_archive() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("bad.tar.gz");
        std::fs::write(&archive, b"this is not a valid gzip archive").unwrap();
        let target = dir.path().join("extracted");
        std::fs::create_dir_all(&target).unwrap();
        let result = extract_layer(&archive, &target);
        assert!(result.is_err());
        match result.unwrap_err() {
            crate::error::CriError::Rootfs(_) => {}
            e => panic!("expected Rootfs error, got: {:?}", e),
        }
    }

    #[test]
    fn test_cleanup_rootfs_nonexistent_container() {
        // Should succeed if directory doesn't exist
        let (_dir, _store, container) = scene();
        assert!(cleanup_rootfs(&container).is_ok());
    }

    fn make_tar_gz(dir: &tempfile::TempDir, entries: &[(&str, &[u8])]) -> PathBuf {
        use flate2::write::GzEncoder;
        use flate2::Compression;
        let archive_path = dir.path().join("layer.tar.gz");
        let file = std::fs::File::create(&archive_path).unwrap();
        let gz = GzEncoder::new(file, Compression::default());
        let mut tar = tar::Builder::new(gz);
        for (name, data) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            tar.append_data(&mut header, name, *data).unwrap();
        }
        tar.finish().unwrap();
        archive_path
    }

    #[test]
    fn test_extract_layer_regular_files() {
        let dir = tempfile::tempdir().unwrap();
        let archive = make_tar_gz(&dir, &[("hello.txt", b"hello world")]);
        let target = dir.path().join("extracted");
        std::fs::create_dir_all(&target).unwrap();
        extract_layer(&archive, &target).unwrap();
        assert!(target.join("hello.txt").exists());
        assert_eq!(
            std::fs::read_to_string(target.join("hello.txt")).unwrap(),
            "hello world"
        );
    }

    /// A whiteout is for the layers below (layer.md, "Whiteouts"). It is
    /// noted, leaves its own layer alone, and is no file in it.
    #[test]
    fn extract_layer_notes_a_whiteout_for_the_layers_below() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("extracted");
        let archive = make_tar_gz(
            &dir,
            &[
                ("kept.txt", b"new"),
                (".wh.kept.txt", b""),
                (".wh.old.txt", b""),
            ],
        );
        let unpacked = extract_layer(&archive, &target).unwrap();
        assert_eq!(
            names_below(&target, &unpacked.whiteouts()),
            ["kept.txt", "old.txt"]
        );
        assert_eq!(std::fs::read(target.join("kept.txt")).unwrap(), b"new");
        assert_eq!(std::fs::read_dir(&target).unwrap().count(), 1);
    }

    /// `paths`, relative to `dir`.
    fn names_below(dir: &Path, paths: &[PathBuf]) -> Vec<String> {
        let dir = dir.canonicalize().unwrap();
        paths
            .iter()
            .map(|p| p.strip_prefix(&dir).unwrap().to_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn test_extract_layer_whiteout_missing_file_ok() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("extracted");
        std::fs::create_dir_all(&target).unwrap();
        let archive = make_tar_gz(&dir, &[(".wh.nonexistent.txt", b"")]);
        // Should not error even if target doesn't exist
        assert!(extract_layer(&archive, &target).is_ok());
    }

    #[test]
    fn extract_layer_notes_an_opaque_folder() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("extracted");
        let archive = make_tar_gz(&dir, &[(".wh..wh..opq", b""), ("sub/.wh..wh..opq", b"")]);
        let unpacked = extract_layer(&archive, &target).unwrap();
        assert_eq!(names_below(&target, &unpacked.opaque()), ["", "sub"]);
        assert!(unpacked.whiteouts().is_empty());
        assert!(
            !target.join(".wh..wh..opq").exists(),
            "the marker is no file"
        );
    }

    #[test]
    fn test_extract_layer_whiteout_in_subdir() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("extracted");
        let archive = make_tar_gz(&dir, &[("subdir/.wh.old.txt", b"")]);
        let unpacked = extract_layer(&archive, &target).unwrap();
        assert_eq!(
            names_below(&target, &unpacked.whiteouts()),
            ["subdir/old.txt"]
        );
        // What marks the whiteout needs a folder to be in.
        assert!(target.join("subdir").is_dir());
    }

    // ── containment: a layer must stay inside its layer directory ────────────
    //
    // These tests run the real `extract_layer` on archives built in memory.
    // The layer directory is `<tmp>/layer`; next to it `<tmp>/outside` holds
    // sentinel files and stands for the rest of the host. A layer that tries
    // to reach outside must be refused with an error that names the member,
    // and nothing outside the layer directory may be created, changed or
    // deleted. None of this needs privileges.

    /// The scratch tree of one test.
    struct Scratch {
        _tmp: tempfile::TempDir,
        /// The crafted archive is kept in a directory of its own.
        archives: tempfile::TempDir,
        /// `<tmp>`, with symlinks resolved.
        root: PathBuf,
        /// `<tmp>/layer`: the directory handed to `extract_layer`.
        layer: PathBuf,
        /// `<tmp>/outside`: `sentinel.txt` and `keep/inner.txt`.
        outside: PathBuf,
    }

    impl Scratch {
        fn new() -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().canonicalize().unwrap();
            let layer = root.join("layer");
            let outside = root.join("outside");
            std::fs::create_dir(&layer).unwrap();
            std::fs::create_dir_all(outside.join("keep")).unwrap();
            std::fs::write(outside.join("sentinel.txt"), b"host data").unwrap();
            std::fs::write(outside.join("keep").join("inner.txt"), b"host data").unwrap();
            Scratch {
                _tmp: tmp,
                archives: tempfile::tempdir().unwrap(),
                root,
                layer,
                outside,
            }
        }

        /// Absolute path of an entry of the `outside` directory, as text.
        fn outside_path(&self, name: &str) -> String {
            self.outside.join(name).to_str().unwrap().to_string()
        }

        /// Everything in the scratch tree except the layer directory: path →
        /// kind, mode, link count and content. Equal snapshots before and
        /// after an extraction mean that nothing outside the layer directory
        /// was created, changed or deleted.
        fn snapshot_outside(&self) -> BTreeMap<PathBuf, String> {
            fn walk(dir: &Path, skip: &Path, seen: &mut BTreeMap<PathBuf, String>) {
                for entry in std::fs::read_dir(dir).unwrap() {
                    let path = entry.unwrap().path();
                    if path == skip {
                        continue;
                    }
                    let meta = std::fs::symlink_metadata(&path).unwrap();
                    let state = if meta.file_type().is_symlink() {
                        format!("symlink to {:?}", std::fs::read_link(&path).unwrap())
                    } else if meta.is_dir() {
                        walk(&path, skip, seen);
                        format!("dir, mode {:o}", meta.mode())
                    } else {
                        format!(
                            "file, mode {:o}, {} link(s), content {:?}",
                            meta.mode(),
                            meta.nlink(),
                            String::from_utf8_lossy(&std::fs::read(&path).unwrap())
                        )
                    };
                    seen.insert(path, state);
                }
            }
            let mut seen = BTreeMap::new();
            let root_mode = std::fs::symlink_metadata(&self.root).unwrap().mode();
            seen.insert(self.root.clone(), format!("dir, mode {:o}", root_mode));
            walk(&self.root, &self.layer, &mut seen);
            seen
        }
    }

    /// One archive member. Its header bytes are filled in directly, because
    /// `tar::Builder::append_data` and `tar::Header::set_path` refuse some of
    /// the names these tests have to feed to `extract_layer`.
    struct RawMember<'a> {
        name: &'a str,
        kind: tar::EntryType,
        link: &'a str,
        mode: u32,
        data: &'a [u8],
    }

    fn file<'a>(name: &'a str, data: &'a [u8]) -> RawMember<'a> {
        RawMember {
            name,
            kind: tar::EntryType::Regular,
            link: "",
            mode: 0o644,
            data,
        }
    }

    fn dir(name: &str) -> RawMember<'_> {
        RawMember {
            name,
            kind: tar::EntryType::Directory,
            link: "",
            mode: 0o755,
            data: b"",
        }
    }

    fn symlink<'a>(name: &'a str, target: &'a str) -> RawMember<'a> {
        RawMember {
            name,
            kind: tar::EntryType::Symlink,
            link: target,
            mode: 0o777,
            data: b"",
        }
    }

    fn hard_link<'a>(name: &'a str, target: &'a str) -> RawMember<'a> {
        RawMember {
            name,
            kind: tar::EntryType::Link,
            link: target,
            mode: 0o644,
            data: b"",
        }
    }

    /// Write `members` as a gzipped tar archive, in the order given.
    fn raw_layer(scratch: &Scratch, members: &[RawMember<'_>]) -> PathBuf {
        use flate2::write::GzEncoder;
        use flate2::Compression;
        let archive_path = scratch.archives.path().join("layer.tar.gz");
        let gz = GzEncoder::new(
            std::fs::File::create(&archive_path).unwrap(),
            Compression::default(),
        );
        let mut tar = tar::Builder::new(gz);
        for member in members {
            let mut header = tar::Header::new_ustar();
            {
                let raw = header.as_old_mut();
                assert!(
                    member.name.len() <= raw.name.len() && member.link.len() <= raw.linkname.len(),
                    "{:?} -> {:?} does not fit a plain tar header",
                    member.name,
                    member.link
                );
                raw.name[..member.name.len()].copy_from_slice(member.name.as_bytes());
                raw.linkname[..member.link.len()].copy_from_slice(member.link.as_bytes());
            }
            header.set_entry_type(member.kind);
            header.set_mode(member.mode);
            header.set_uid(0);
            header.set_gid(0);
            header.set_mtime(1_700_000_000);
            header.set_size(member.data.len() as u64);
            header.set_cksum();
            tar.append(&header, member.data).unwrap();
        }
        tar.into_inner().unwrap().finish().unwrap();
        archive_path
    }

    /// Extract `members` as one layer and assert that the layer is refused
    /// with an error naming `offender`, and that nothing outside the layer
    /// directory was created, changed or deleted. Returns the error text.
    fn assert_layer_rejected(
        scratch: &Scratch,
        members: &[RawMember<'_>],
        offender: &str,
    ) -> String {
        let archive = raw_layer(scratch, members);
        let before = scratch.snapshot_outside();
        let result = extract_layer(&archive, &scratch.layer);
        let after = scratch.snapshot_outside();
        assert_eq!(
            before, after,
            "extracting {offender:?} touched paths outside the layer directory \
             (extract_layer returned {result:?})"
        );
        match result {
            Err(CriError::Rootfs(msg)) => {
                assert!(
                    msg.contains(offender),
                    "the error does not name the member {offender:?}: {msg}"
                );
                msg
            }
            other => panic!("a layer with {offender:?} must be rejected, got {other:?}"),
        }
    }

    /// `assert_layer_rejected` for a member that would land outside the
    /// layer directory: the error also has to say so.
    fn assert_escape_rejected(scratch: &Scratch, members: &[RawMember<'_>], offender: &str) {
        let msg = assert_layer_rejected(scratch, members, offender);
        assert!(
            msg.contains("outside"),
            "the error for {offender:?} does not say that it leads outside: {msg}"
        );
    }

    #[test]
    fn extract_layer_rejects_parent_dir_members() {
        for name in [
            "../escaped.txt",
            "../outside/sentinel.txt",
            "sub/../../escaped.txt",
            "./../outside/keep/inner.txt",
        ] {
            let scratch = Scratch::new();
            assert_escape_rejected(&scratch, &[file(name, b"from the layer")], name);
        }
    }

    /// A directory member has no content to write, but it has a mode.
    #[test]
    fn extract_layer_rejects_parent_dir_directory_member() {
        let scratch = Scratch::new();
        let mut member = dir("..");
        member.mode = 0o700;
        assert_escape_rejected(&scratch, &[member], "..");
    }

    /// `..` is rejected as such, also where the name would resolve to a
    /// path inside the layer directory: member names are not normalised.
    #[test]
    fn extract_layer_rejects_parent_dir_component_that_stays_inside() {
        let scratch = Scratch::new();
        let name = "etc/../hostname";
        assert_layer_rejected(&scratch, &[file(name, b"cave\n")], name);
        assert!(!scratch.layer.join("hostname").exists());
    }

    /// A `/` at the start of a name is the top of the layer, as it is the
    /// top of the root file system in a container.
    #[test]
    fn extract_layer_takes_absolute_members_below_the_layer() {
        for target in ["sentinel.txt", "created.txt", "keep/created.txt"] {
            let scratch = Scratch::new();
            let before = scratch.snapshot_outside();
            let name = scratch.outside_path(target);
            let members = [
                file(&name, b"from the layer"),
                hard_link("/again", &name),
                hard_link("third", &name),
            ];
            extract_layer(&raw_layer(&scratch, &members), &scratch.layer).unwrap();
            for name in [name.trim_start_matches('/'), "again", "third"] {
                let content = std::fs::read(scratch.layer.join(name)).unwrap();
                assert_eq!(content, b"from the layer", "{name}");
            }
            assert_eq!(scratch.snapshot_outside(), before);
        }
        let scratch = Scratch::new();
        let before = scratch.snapshot_outside();
        let name = scratch.outside_path("keep");
        let mut member = dir(&name);
        member.mode = 0o700;
        extract_layer(&raw_layer(&scratch, &[member]), &scratch.layer).unwrap();
        let made = scratch.layer.join(name.trim_start_matches('/'));
        assert_eq!(std::fs::metadata(made).unwrap().mode() & 0o777, 0o700);
        assert_eq!(scratch.snapshot_outside(), before);

        // A `..` is refused after a `/` as well.
        for name in ["/../outside/created.txt", "/etc/../../outside/x"] {
            let scratch = Scratch::new();
            assert_escape_rejected(&scratch, &[file(name, b"from the layer")], name);
            let link = hard_link("second", name);
            assert_escape_rejected(&scratch, &[link], "second");
        }
    }

    /// A symlink member may point anywhere: it is data. What must not happen
    /// is that a later member is created by following it out of the layer.
    #[test]
    fn extract_layer_rejects_write_through_symlink_pointing_outside() {
        for relative_target in [false, true] {
            for (through, is_dir) in [
                ("escape/planted.txt", false),
                ("escape/sentinel.txt", false),
                ("escape/sub/deeper/planted.txt", false),
                ("escape/newdir", true),
                ("escape/keep", true),
            ] {
                let scratch = Scratch::new();
                let absolute = scratch.outside_path("");
                let target = if relative_target {
                    "../outside"
                } else {
                    absolute.as_str()
                };
                let mut second = if is_dir {
                    dir(through)
                } else {
                    file(through, b"from the layer")
                };
                if is_dir {
                    second.mode = 0o700;
                }
                assert_escape_rejected(&scratch, &[symlink("escape", target), second], through);
            }
        }
    }

    #[test]
    fn extract_layer_rejects_hard_link_to_target_outside() {
        // Absolute link name.
        let scratch = Scratch::new();
        let target = scratch.outside_path("sentinel.txt");
        assert_escape_rejected(&scratch, &[hard_link("stolen", &target)], "stolen");
        assert!(std::fs::symlink_metadata(scratch.layer.join("stolen")).is_err());

        // Link name that climbs out of the layer directory.
        let scratch = Scratch::new();
        assert_escape_rejected(
            &scratch,
            &[hard_link("sub/stolen", "../outside/sentinel.txt")],
            "sub/stolen",
        );
        assert!(std::fs::symlink_metadata(scratch.layer.join("sub/stolen")).is_err());

        // Link name whose folder is a symlink that points outside.
        let scratch = Scratch::new();
        let target = scratch.outside_path("");
        assert_escape_rejected(
            &scratch,
            &[
                symlink("dir", &target),
                hard_link("second", "dir/sentinel.txt"),
            ],
            "second",
        );
        assert!(std::fs::symlink_metadata(scratch.layer.join("second")).is_err());

        // A symlink inside the layer that points outside gets a second name.
        // What it points to is not touched.
        let scratch = Scratch::new();
        let before = scratch.snapshot_outside();
        let target = scratch.outside_path("sentinel.txt");
        let members = [symlink("peek", &target), hard_link("second", "peek")];
        extract_layer(&raw_layer(&scratch, &members), &scratch.layer).unwrap();
        let second = std::fs::read_link(scratch.layer.join("second")).unwrap();
        assert_eq!(second, Path::new(&target));
        assert_eq!(std::fs::metadata(&target).unwrap().nlink(), 1);
        assert_eq!(scratch.snapshot_outside(), before);
    }

    /// The second of two safeguards: even if a note were left of a folder
    /// that is a link by now, or has one further up, nothing is done there.
    #[test]
    fn what_is_noted_is_not_done_through_a_link() {
        let scratch = Scratch::new();
        let before = scratch.snapshot_outside();
        std::fs::create_dir_all(scratch.layer.join("dir")).unwrap();
        let outside = scratch.outside_path("");
        std::os::unix::fs::symlink(&outside, scratch.layer.join("link")).unwrap();
        std::os::unix::fs::symlink("../../outside", scratch.layer.join("dir/up")).unwrap();
        let layer = scratch.layer.canonicalize().unwrap();
        let time = |path: &Path| std::fs::metadata(path).unwrap().mtime();
        let kept = Path::new(&outside).join("keep");
        let times = (time(Path::new(&outside)), time(&kept));
        for folder in ["link", "link/keep", "dir/up", "dir/up/keep", "dir/../link"] {
            let deleted = |name: &str| Notes {
                whiteouts: BTreeSet::from([OsStr::new(name).into()]),
                ..Default::default()
            };
            for notes in [
                deleted("sentinel.txt"),
                deleted("created.txt"),
                Notes {
                    opaque: true,
                    ..Default::default()
                },
                Notes {
                    time: Some(1),
                    ..Default::default()
                },
            ] {
                let mut noted = Unpacked::default();
                *noted.about(layer.join(folder)) = notes;
                assert!(finish_layer(&layer, &noted).is_err(), "{noted:?}");
            }
        }
        assert_eq!(scratch.snapshot_outside(), before);
        assert_eq!((time(Path::new(&outside)), time(&kept)), times);
        // In a real folder it is.
        let mut noted = Unpacked::default();
        noted.about(layer.join("dir")).time = Some(1_700_000_000);
        noted.about(layer.clone()).time = Some(5);
        assert!(!finish_layer(&layer, &noted).unwrap());
        assert_eq!((time(&layer.join("dir")), time(&layer)), (1_700_000_000, 5));
    }

    #[test]
    fn extract_layer_rejects_whiteout_with_escaping_path() {
        for name in [
            "../outside/.wh.sentinel.txt",
            "../outside/.wh.keep",
            "../.wh.outside",
            "sub/../../outside/keep/.wh.inner.txt",
        ] {
            let scratch = Scratch::new();
            assert_escape_rejected(&scratch, &[file(name, b"")], name);
        }
        for name in [".wh.sentinel.txt", ".wh.keep"] {
            assert_noted_below_the_layer(name);
        }
    }

    /// The deletion `name` with the whole path of the folder outside before
    /// it concerns the folder of that name in the layer.
    fn assert_noted_below_the_layer(name: &str) {
        let scratch = Scratch::new();
        let before = scratch.snapshot_outside();
        let name = scratch.outside_path(name);
        let noted = extract_layer(&raw_layer(&scratch, &[file(&name, b"")]), &scratch.layer);
        let noted = noted.unwrap();
        let layer = scratch.layer.canonicalize().unwrap();
        let paths = [noted.whiteouts(), noted.opaque()].concat();
        assert_eq!(paths.len(), 1, "{name}");
        assert!(paths[0].starts_with(&layer), "{name}: {paths:?}");
        assert_eq!(scratch.snapshot_outside(), before);
    }

    /// The name after `.wh.` has to be one entry of the whiteout's own
    /// directory. `.wh...` would name the parent of the layer directory.
    #[test]
    fn extract_layer_rejects_whiteout_naming_the_parent_directory() {
        let scratch = Scratch::new();
        assert_escape_rejected(&scratch, &[file(".wh...", b"")], ".wh...");
    }

    /// `.wh.` and `.wh..` name the directory the whiteout itself is in.
    #[test]
    fn extract_layer_rejects_whiteout_naming_its_own_directory() {
        for name in [".wh.", ".wh..", "etc/.wh.", "etc/.wh.."] {
            let scratch = Scratch::new();
            std::fs::create_dir(scratch.layer.join("etc")).unwrap();
            std::fs::write(scratch.layer.join("etc/hostname"), b"cave\n").unwrap();
            let msg = assert_layer_rejected(&scratch, &[file(name, b"")], name);
            assert!(msg.contains("whiteout"), "unexpected error: {msg}");
            assert_eq!(
                std::fs::read(scratch.layer.join("etc/hostname")).unwrap(),
                b"cave\n",
                "{name:?} removed the contents of the layer directory"
            );
        }
    }

    #[test]
    fn extract_layer_rejects_opaque_marker_in_escaping_directory() {
        for name in [
            "../.wh..wh..opq",
            "../outside/.wh..wh..opq",
            "../outside/keep/.wh..wh..opq",
            "../created/deeper/.wh..wh..opq",
        ] {
            let scratch = Scratch::new();
            assert_escape_rejected(&scratch, &[file(name, b"")], name);
        }
        for name in [".wh..wh..opq", "created/.wh..wh..opq"] {
            assert_noted_below_the_layer(name);
        }
    }

    #[test]
    fn extract_layer_rejects_whiteout_reached_through_symlinked_directory() {
        for relative_target in [false, true] {
            for through in [
                "escape/.wh.sentinel.txt",
                "escape/.wh.keep",
                "escape/keep/.wh.inner.txt",
                "escape/.wh..wh..opq",
                "escape/keep/.wh..wh..opq",
                "escape/created/.wh..wh..opq",
            ] {
                let scratch = Scratch::new();
                let absolute = scratch.outside_path("");
                let target = if relative_target {
                    "../outside"
                } else {
                    absolute.as_str()
                };
                assert_escape_rejected(
                    &scratch,
                    &[symlink("escape", target), file(through, b"")],
                    through,
                );
            }
        }
    }

    /// The opaque marker is a new, empty file: an entry that already has
    /// its name is not written through.
    #[test]
    fn extract_layer_opaque_marker_does_not_write_through_an_existing_symlink() {
        let scratch = Scratch::new();
        std::os::unix::fs::symlink(
            scratch.outside.join("sentinel.txt"),
            scratch.layer.join(".wh..wh..opq"),
        )
        .unwrap();
        let archive = raw_layer(&scratch, &[file(".wh..wh..opq", b"")]);
        let before = scratch.snapshot_outside();

        extract_layer(&archive, &scratch.layer).unwrap();

        assert_eq!(before, scratch.snapshot_outside());
    }

    /// A whiteout names an entry. If that entry is a symlink, the link is
    /// meant and not what it points to.
    #[test]
    fn extract_layer_whiteout_of_a_symlink_names_the_link_not_its_target() {
        let scratch = Scratch::new();
        let outside_dir = scratch.outside_path("keep");
        let outside_file = scratch.outside_path("sentinel.txt");
        let archive = raw_layer(
            &scratch,
            &[
                symlink("to-dir", &outside_dir),
                symlink("to-file", &outside_file),
                file(".wh.to-dir", b""),
                file(".wh.to-file", b""),
            ],
        );
        let before = scratch.snapshot_outside();

        let unpacked = extract_layer(&archive, &scratch.layer).unwrap();

        assert_eq!(before, scratch.snapshot_outside());
        assert_eq!(
            names_below(&scratch.layer, &unpacked.whiteouts()),
            ["to-dir", "to-file"]
        );
    }

    /// A regular member whose name is taken by a symlink replaces the link.
    #[test]
    fn extract_layer_file_member_replaces_a_symlink_instead_of_writing_through_it() {
        let scratch = Scratch::new();
        let outside_file = scratch.outside_path("sentinel.txt");
        let archive = raw_layer(
            &scratch,
            &[
                symlink("motd", &outside_file),
                file("motd", b"from the layer"),
            ],
        );
        let before = scratch.snapshot_outside();

        extract_layer(&archive, &scratch.layer).unwrap();

        assert_eq!(before, scratch.snapshot_outside());
        let motd = scratch.layer.join("motd");
        assert!(std::fs::symlink_metadata(&motd).unwrap().is_file());
        assert_eq!(std::fs::read(&motd).unwrap(), b"from the layer");
    }

    // ── legitimate layers keep extracting ─────────────────────────────────────

    #[test]
    fn extract_layer_keeps_legitimate_members_working() {
        let scratch = Scratch::new();
        let archive = raw_layer(
            &scratch,
            &[
                dir("./"),
                dir("etc/"),
                file("etc/hostname", b"cave\n"),
                // Parent directories that have no member of their own.
                file("usr/lib/libx.so", b"x"),
                file("./opt/tool", b"tool"),
                // Symlinks are stored as they are, wherever they point.
                symlink("etc/alias", "hostname"),
                symlink("etc/mtab", "/proc/mounts"),
                symlink("up", "../outside"),
                // A member reached through a symlink that stays inside.
                symlink("lib", "usr/lib"),
                file("lib/liby.so", b"y"),
            ],
        );
        let before = scratch.snapshot_outside();

        extract_layer(&archive, &scratch.layer).unwrap();

        assert_eq!(before, scratch.snapshot_outside());
        let layer = &scratch.layer;
        assert!(layer.join("etc").is_dir());
        assert_eq!(
            std::fs::read(layer.join("etc/hostname")).unwrap(),
            b"cave\n"
        );
        assert_eq!(std::fs::read(layer.join("usr/lib/libx.so")).unwrap(), b"x");
        assert_eq!(std::fs::read(layer.join("opt/tool")).unwrap(), b"tool");
        assert_eq!(
            std::fs::read_link(layer.join("etc/alias")).unwrap(),
            Path::new("hostname")
        );
        assert_eq!(std::fs::read(layer.join("etc/alias")).unwrap(), b"cave\n");
        assert_eq!(
            std::fs::read_link(layer.join("etc/mtab")).unwrap(),
            Path::new("/proc/mounts")
        );
        assert_eq!(
            std::fs::read_link(layer.join("up")).unwrap(),
            Path::new("../outside")
        );
        assert_eq!(
            std::fs::read_link(layer.join("lib")).unwrap(),
            Path::new("usr/lib")
        );
        assert_eq!(std::fs::read(layer.join("usr/lib/liby.so")).unwrap(), b"y");
    }

    /// The link name of a hard link member is a path in the layer, not a
    /// path relative to the working directory of the process.
    #[test]
    fn extract_layer_hard_link_inside_the_layer() {
        let scratch = Scratch::new();
        let archive = raw_layer(
            &scratch,
            &[
                file("bin/busybox", b"applet"),
                hard_link("bin/sh", "bin/busybox"),
                hard_link("sbin/init", "./bin/busybox"),
            ],
        );
        let before = scratch.snapshot_outside();

        extract_layer(&archive, &scratch.layer).unwrap();

        assert_eq!(before, scratch.snapshot_outside());
        let original = std::fs::metadata(scratch.layer.join("bin/busybox")).unwrap();
        for link in ["bin/sh", "sbin/init"] {
            let linked = std::fs::metadata(scratch.layer.join(link)).unwrap();
            assert_eq!(linked.ino(), original.ino(), "{link} is not a hard link");
        }
        assert_eq!(original.nlink(), 3);
    }

    #[test]
    fn extract_layer_notes_whiteouts_with_their_resolved_folder() {
        let scratch = Scratch::new();
        let layer = &scratch.layer;
        let archive = raw_layer(
            &scratch,
            &[
                file("etc/.wh.old.conf", b""),
                file("./var/.wh.cache", b""),
                // The folder of an opaque marker is created if needed.
                file("srv/data/.wh..wh..opq", b""),
                file("etc/.wh..wh..opq", b""),
                // A folder reached through a symlink that stays inside.
                dir("usr/lib"),
                symlink("lib", "usr/lib"),
                file("lib/.wh.old.so", b""),
            ],
        );
        let before = scratch.snapshot_outside();

        let unpacked = extract_layer(&archive, layer).unwrap();

        assert_eq!(before, scratch.snapshot_outside());
        assert_eq!(
            names_below(layer, &unpacked.whiteouts()),
            ["etc/old.conf", "usr/lib/old.so", "var/cache"]
        );
        assert_eq!(names_below(layer, &unpacked.opaque()), ["etc", "srv/data"]);
        for folder in ["etc", "var", "srv/data", "usr/lib"] {
            assert_eq!(std::fs::read_dir(layer.join(folder)).unwrap().count(), 0);
        }
    }

    /// Fifos and devices are not files with their name, as `tar` makes them.
    #[test]
    fn extract_layer_makes_a_fifo() {
        use std::os::unix::fs::FileTypeExt;
        let scratch = Scratch::new();
        let mut pipe = file("run/pipe", b"");
        pipe.kind = tar::EntryType::Fifo;
        pipe.mode = 0o620;
        extract_layer(&raw_layer(&scratch, &[pipe]), &scratch.layer).unwrap();
        let meta = std::fs::symlink_metadata(scratch.layer.join("run/pipe")).unwrap();
        assert!(meta.file_type().is_fifo());
        assert_eq!(meta.mode() & 0o7777, 0o620);
    }

    /// "In all other cases, the implementation MUST do the semantic
    /// equivalent of … removing the file path … recreating the file path"
    /// (layer.md, "Changeset over existing files").
    #[test]
    fn extract_layer_a_later_member_replaces_an_earlier_one_of_another_kind() {
        let scratch = Scratch::new();
        let archive = raw_layer(
            &scratch,
            &[
                file("was-file", b"x"),
                dir("was-file"),
                file("was-file/inside", b"y"),
                dir("was-dir"),
                file("was-dir/gone", b"z"),
                file("was-dir", b"file now"),
                file("source", b"s"),
                file("was-other", b"o"),
                hard_link("was-other", "source"),
            ],
        );
        extract_layer(&archive, &scratch.layer).unwrap();
        let read = |name: &str| std::fs::read(scratch.layer.join(name)).unwrap();
        assert_eq!(read("was-file/inside"), b"y");
        assert_eq!(read("was-dir"), b"file now");
        assert_eq!(read("was-other"), b"s");
    }

    // ── overlay mount arguments (Linux) ───────────────────────────────────────
    //
    // The mount itself needs CAP_SYS_ADMIN; what is passed to it is computed
    // by two pure functions that are tested here.

    /// overlayfs stacks `lowerdir=a:b:c` with `a` on top. Image layers are
    /// listed base first, so the last layer has to come first.
    #[test]
    fn overlay_lower_dirs_lists_the_layers_topmost_first() {
        let layers = ["base", "middle", "top"].map(|name| UnpackedLayer {
            folder: name.into(),
            hides_lower: false,
        });
        assert_eq!(
            overlay_lower_dirs(&layers),
            ["top", "middle", "base"].map(PathBuf::from)
        );
        assert!(overlay_lower_dirs(&[]).is_empty());
    }

    /// The top folder of an overlay shows all layers, whatever they say. So
    /// a layer that hides those below ends the list.
    #[test]
    fn overlay_lower_dirs_ends_at_a_layer_that_hides_those_below() {
        let layers = [("base", false), ("middle", true), ("top", false)].map(|(name, hides)| {
            UnpackedLayer {
                folder: name.into(),
                hides_lower: hides,
            }
        });
        assert_eq!(
            overlay_lower_dirs(&layers),
            ["top", "middle"].map(PathBuf::from)
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn overlay_options_name_the_lower_upper_and_work_directories() {
        let lower = [PathBuf::from("/c/layer_1"), PathBuf::from("/c/layer_0")];

        let opts = overlay_options(&lower, Path::new("/c/upper"), Path::new("/c/work"));

        assert_eq!(
            opts,
            "lowerdir=/c/layer_1:/c/layer_0,upperdir=/c/upper,workdir=/c/work"
        );
    }

    #[test]
    fn test_cleanup_rootfs_removes_created_dir() {
        let (_dir, _store, container) = scene();
        std::fs::create_dir_all(container.join("merged")).unwrap();
        cleanup_rootfs(&container).unwrap();
        assert!(!container.exists());
        assert!(container.parent().unwrap().exists());
    }

    #[test]
    fn what_was_written_is_counted_without_following_links() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(usage(dir.path()).unwrap(), (0, 0));
        std::fs::create_dir(dir.path().join("a")).unwrap();
        std::fs::write(dir.path().join("a/file"), vec![1u8; 100_000]).unwrap();
        std::os::unix::fs::symlink("/", dir.path().join("a/link")).unwrap();
        let (bytes, files) = usage(dir.path()).unwrap();
        assert_eq!(files, 3);
        assert!((100_000..200_000).contains(&bytes), "{bytes}");
        assert_eq!(usage(&dir.path().join("gone")).unwrap(), (0, 0));
    }
}
