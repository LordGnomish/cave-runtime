// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Which user and groups a container runs as.
//!
//! A pod gives numbers, an image gives a name or number for the user and,
//! after a colon, for the group. Names are looked up in the `/etc/passwd`
//! and `/etc/group` of the image. These files, and every link on the way to
//! them, are made by whoever made the image, so they are opened with the
//! root file system as the top: no link leads out of it.

use crate::error::{CriError, CriResult};
use crate::models::SecurityContext;
use crate::oci_spec::OciUser;
use std::path::Path;

/// `/etc/passwd` and `/etc/group` are read up to this size.
const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;

struct User {
    name: String,
    uid: u32,
    gid: u32,
}

struct Group {
    name: String,
    gid: u32,
    members: Vec<String>,
}

/// The user and groups for a container with the root file system `rootfs`.
///
/// `user` is what the container or its image says, `security` what the pod
/// says, which counts more. The groups that `/etc/group` lists the user in
/// are added, as are the supplemental groups of the pod. A number that is
/// not in the files stands for itself, with the group 0 if none is given.
pub(crate) fn resolve(
    rootfs: &Path,
    user: Option<&str>,
    security: &SecurityContext,
) -> CriResult<OciUser> {
    let wanted = match security.run_as_user {
        Some(uid) => uid.to_string(),
        None => user.filter(|u| !u.is_empty()).unwrap_or("0").to_string(),
    };
    let (user, group) = match wanted.split_once(':') {
        Some((user, group)) => (user, Some(group)),
        None => (wanted.as_str(), None),
    };
    if user.is_empty() || group.is_some_and(|g| g.is_empty() || g.contains(':')) {
        return Err(CriError::Runtime(format!(
            "{wanted:?} is no user: expected `user` or `user:group`"
        )));
    }

    let users = users(&read_inside(rootfs, "etc/passwd")?);
    let groups = groups(&read_inside(rootfs, "etc/group")?);
    // A name can consist of digits, so names come first.
    let entry = users
        .iter()
        .find(|u| u.name == user)
        .or_else(|| users.iter().find(|u| Some(u.uid) == number(user)));
    let uid = entry.map(|u| u.uid).or_else(|| number(user));
    let Some(uid) = uid else {
        return Err(CriError::Runtime(format!(
            "the user {user:?} is not in the /etc/passwd of the image"
        )));
    };
    let gid = match (security.run_as_group, group) {
        (Some(gid), _) => gid,
        (None, Some(group)) => groups
            .iter()
            .find(|g| g.name == group)
            .map(|g| g.gid)
            .or_else(|| number(group))
            .ok_or_else(|| {
                CriError::Runtime(format!(
                    "the group {group:?} is not in the /etc/group of the image"
                ))
            })?,
        (None, None) => entry.map_or(0, |u| u.gid),
    };
    if security.run_as_non_root && uid == 0 {
        return Err(CriError::Runtime(format!(
            "the pod asks for runAsNonRoot, and {wanted:?} is root"
        )));
    }

    let member_of = groups
        .iter()
        .filter(|g| entry.is_some_and(|u| g.members.contains(&u.name)))
        .map(|g| g.gid);
    let mut additional_gids = vec![gid];
    for gid in member_of.chain(security.supplemental_groups.iter().copied()) {
        if !additional_gids.contains(&gid) {
            additional_gids.push(gid);
        }
    }
    Ok(OciUser {
        uid,
        gid,
        additional_gids,
    })
}

/// A user or group id. The largest number means "leave it as it is" to the
/// kernel and is none.
fn number(text: &str) -> Option<u32> {
    let digits = !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    let id = digits.then(|| text.parse().ok()).flatten()?;
    (id != u32::MAX).then_some(id)
}

/// `name:password:uid:gid:gecos:home:shell`. Lines that are none are left
/// out, as the C library does.
fn users(passwd: &str) -> Vec<User> {
    let line = |line: &str| {
        let mut fields = line.split(':');
        Some(User {
            name: fields.next().filter(|n| !n.is_empty())?.to_string(),
            uid: number(fields.nth(1)?)?,
            gid: number(fields.next()?)?,
        })
    };
    passwd.lines().filter_map(line).collect()
}

/// `name:password:gid:member,member`.
fn groups(group: &str) -> Vec<Group> {
    let line = |line: &str| {
        let mut fields = line.split(':');
        Some(Group {
            name: fields.next().filter(|n| !n.is_empty())?.to_string(),
            gid: number(fields.nth(1)?)?,
            members: fields
                .next()
                .unwrap_or("")
                .split(',')
                .map(|member| member.trim().to_string())
                .filter(|member| !member.is_empty())
                .collect(),
        })
    };
    group.lines().filter_map(line).collect()
}

/// The content of the file `name` as a process sees it whose top folder is
/// `rootfs`; empty if there is none.
///
/// openat2(2) with `RESOLVE_IN_ROOT` lets the kernel do this: links are
/// followed below `rootfs`, also while a container changes them.
#[cfg(target_os = "linux")]
fn read_inside(rootfs: &Path, name: &str) -> CriResult<String> {
    use nix::errno::Errno;
    use nix::fcntl::{openat2, OFlag, OpenHow, ResolveFlag};
    use std::io::Read;
    use std::os::fd::AsRawFd;

    let failed = |why: String| CriError::Runtime(format!("/{name} of the image: {why}"));
    let top = std::fs::File::open(rootfs).map_err(|e| failed(e.to_string()))?;
    let how = OpenHow::new()
        // Without waiting for the other side of a fifo.
        .flags(OFlag::O_RDONLY | OFlag::O_CLOEXEC | OFlag::O_NONBLOCK | OFlag::O_NOCTTY)
        .resolve(ResolveFlag::RESOLVE_IN_ROOT | ResolveFlag::RESOLVE_NO_MAGICLINKS);
    let fd = match openat2(top.as_raw_fd(), name, how) {
        Ok(fd) => fd,
        Err(Errno::ENOENT | Errno::ENOTDIR) => return Ok(String::new()),
        Err(Errno::ENOSYS) => {
            return Err(failed(
                "containers need Linux 5.6 or later (openat2)".into(),
            ))
        }
        Err(e) => return Err(failed(e.to_string())),
    };
    // The same open file once more, this time as one that closes itself.
    let again = std::path::PathBuf::from(format!("/proc/self/fd/{fd}"));
    let opened = match std::fs::metadata(&again) {
        Ok(meta) if meta.is_file() => std::fs::File::open(&again),
        Ok(_) => Err(std::io::Error::other("it is no file")),
        Err(e) => Err(e),
    };
    nix::unistd::close(fd).ok();
    let mut content = Vec::new();
    opened
        .and_then(|file| file.take(MAX_FILE_BYTES + 1).read_to_end(&mut content))
        .map_err(|e| failed(e.to_string()))?;
    if content.len() as u64 > MAX_FILE_BYTES {
        return Err(failed(format!("it is larger than {MAX_FILE_BYTES} bytes")));
    }
    Ok(String::from_utf8_lossy(&content).into_owned())
}

#[cfg(not(target_os = "linux"))]
fn read_inside(_rootfs: &Path, _name: &str) -> CriResult<String> {
    Err(CriError::Runtime("containers need Linux".into()))
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    const PASSWD: &str = "root:x:0:0:root:/root:/bin/sh\n\
        # a remark, and a line that is none\n\
        nonsense\n\
        app:x:1000:2000:App:/srv:/sbin/nologin\n\
        other:x:1001:notanumber::/:\n\
        1234:x:4321:44::/:\n";
    const GROUP: &str = "root:x:0:\nwheel:x:10:root,app\nstaff:x:50:\nmedia:x:60:other, app\n\
        2000:x:70:\nappgroup:x:2000:\n";

    fn image() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("etc")).unwrap();
        std::fs::write(root.path().join("etc/passwd"), PASSWD).unwrap();
        std::fs::write(root.path().join("etc/group"), GROUP).unwrap();
        root
    }

    fn ids(root: &Path, user: &str) -> (u32, u32, Vec<u32>) {
        let found = resolve(root, Some(user), &SecurityContext::default())
            .unwrap_or_else(|e| panic!("{user:?}: {e}"));
        (found.uid, found.gid, found.additional_gids)
    }

    #[test]
    fn users_and_groups_are_given_by_name_or_number() {
        let root = image();
        let root = root.path();
        for (user, expected) in [
            ("app", (1000, 2000, vec![2000, 10, 60])),
            ("1000", (1000, 2000, vec![2000, 10, 60])),
            ("app:staff", (1000, 50, vec![50, 10, 60])),
            ("app:50", (1000, 50, vec![50, 10, 60])),
            ("1000:staff", (1000, 50, vec![50, 10, 60])),
            ("root", (0, 0, vec![0, 10])),
            // Not in the files: a number can stand for itself.
            ("4242", (4242, 0, vec![0])),
            ("4242:4343", (4242, 4343, vec![4343])),
            // A number is a number, also if somebody has it as a name.
            ("1234", (1234, 0, vec![0])),
            ("1234:2000", (1234, 2000, vec![2000])),
            ("app:2000", (1000, 2000, vec![2000, 10, 60])),
        ] {
            assert_eq!(ids(root, user), expected, "{user:?}");
        }
    }

    #[test]
    fn without_a_user_a_container_runs_as_root() {
        let root = image();
        let found = resolve(root.path(), None, &SecurityContext::default()).unwrap();
        assert_eq!((found.uid, found.gid), (0, 0));
        // An image does not need the files for that.
        let empty = tempfile::tempdir().unwrap();
        let found = resolve(empty.path(), None, &SecurityContext::default()).unwrap();
        assert_eq!(
            (found.uid, found.gid, found.additional_gids),
            (0, 0, vec![0])
        );
        assert_eq!(ids(empty.path(), "7"), (7, 0, vec![0]));
    }

    #[test]
    fn a_user_or_group_that_is_not_there_is_an_error() {
        let root = image();
        for (user, named) in [
            ("nobody", "nobody"),
            ("app:nogroup", "nogroup"),
            ("other", "other"),
            ("4294967295", "4294967295"),
            ("4294967296", "4294967296"),
            ("-1", "-1"),
            ("app:", "app:"),
            (":staff", ":staff"),
            ("a:b:c", "a:b:c"),
        ] {
            match resolve(root.path(), Some(user), &SecurityContext::default()) {
                Err(e) => assert!(e.to_string().contains(named), "{user:?}: {e}"),
                Ok(found) => panic!("{user:?} was taken for {found:?}"),
            }
        }
    }

    /// The pod gives a number, so it is never looked up as a name.
    #[test]
    fn the_user_of_a_pod_is_a_number() {
        let root = image();
        let security = SecurityContext {
            run_as_user: Some(1234),
            ..Default::default()
        };
        for user in [None, Some("app"), Some("root:root")] {
            let found = resolve(root.path(), user, &security).unwrap();
            assert_eq!((found.uid, found.gid), (1234, 0), "{user:?}");
        }
    }

    /// The pod counts more than the image, and its groups come on top.
    #[test]
    fn the_security_context_overrides_the_image() {
        let root = image();
        let security = SecurityContext {
            run_as_user: Some(0),
            supplemental_groups: vec![300, 10, 301],
            ..Default::default()
        };
        let found = resolve(root.path(), Some("app"), &security).unwrap();
        assert_eq!((found.uid, found.gid), (0, 0));
        assert_eq!(found.additional_gids, [0, 10, 300, 301]);

        let security = SecurityContext {
            run_as_group: Some(77),
            ..Default::default()
        };
        let found = resolve(root.path(), Some("app"), &security).unwrap();
        assert_eq!((found.uid, found.gid), (1000, 77));
        assert_eq!(found.additional_gids, [77, 10, 60]);
    }

    #[test]
    fn run_as_non_root_refuses_root_under_any_name() {
        let root = image();
        std::fs::write(
            root.path().join("etc/passwd"),
            "toor:x:0:5::/:\napp:x:1000:0::/:\n",
        )
        .unwrap();
        let security = SecurityContext {
            run_as_non_root: true,
            ..Default::default()
        };
        for user in [None, Some("0"), Some("toor"), Some("0:0")] {
            let why = resolve(root.path(), user, &security)
                .unwrap_err()
                .to_string();
            assert!(why.contains("runAsNonRoot"), "{user:?}: {why}");
        }
        assert_eq!(
            resolve(root.path(), Some("app"), &security).unwrap().uid,
            1000
        );
        let security = SecurityContext {
            run_as_user: Some(5),
            ..security
        };
        assert_eq!(resolve(root.path(), None, &security).unwrap().uid, 5);
    }

    /// The files are those of the image. A link in the image is followed the
    /// way the container would see it and never leads out of the image.
    #[test]
    fn links_are_followed_inside_the_image_only() {
        let image = image();
        let root = image.path().join("rootfs");
        std::fs::create_dir_all(root.join("etc")).unwrap();
        std::fs::create_dir_all(root.join("usr/lib")).unwrap();
        std::fs::write(root.join("usr/lib/passwd"), "app:x:7:8::/:\n").unwrap();
        std::fs::write(image.path().join("passwd"), "app:x:666:666::/:\n").unwrap();

        symlink("/usr/lib/passwd", root.join("etc/passwd")).unwrap();
        assert_eq!(ids(&root, "app").0, 7);

        // More steps up than there are folders end at the top of the image.
        std::fs::remove_file(root.join("etc/passwd")).unwrap();
        symlink("../../../usr/lib/passwd", root.join("etc/passwd")).unwrap();
        assert_eq!(ids(&root, "app").0, 7);

        for target in [
            "../../passwd".to_string(),
            image.path().join("passwd").display().to_string(),
            "/proc/self/root/etc/passwd".to_string(),
        ] {
            std::fs::remove_file(root.join("etc/passwd")).unwrap();
            symlink(&target, root.join("etc/passwd")).unwrap();
            let found = resolve(&root, Some("app"), &SecurityContext::default());
            assert!(found.is_err(), "{target}: {found:?}");
        }
    }

    /// Reading a fifo would wait for a writer.
    #[test]
    fn something_else_than_a_file_is_not_waited_for() {
        let root = image();
        let passwd = root.path().join("etc/passwd");
        std::fs::remove_file(&passwd).unwrap();
        nix::unistd::mkfifo(&passwd, nix::sys::stat::Mode::S_IRUSR).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let path = root.path().to_path_buf();
        std::thread::spawn(move || {
            tx.send(resolve(&path, Some("app"), &SecurityContext::default()).is_err())
        });
        let refused = rx.recv_timeout(std::time::Duration::from_secs(10));
        assert_eq!(refused, Ok(true));
    }
}
