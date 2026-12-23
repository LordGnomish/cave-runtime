// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors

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
            // A name of digits is a name before it is a number.
            ("1234", (4321, 44, vec![44])),
            ("app:2000", (1000, 70, vec![70, 10, 60])),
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
