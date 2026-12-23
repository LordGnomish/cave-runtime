// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Names that come from outside and lead to a file, a cgroup or a signal.
//!
//! The ids of containers are not among them: they are made here. Mounts and
//! the names in the specification are checked where that is made
//! (`bundle.rs`), references of images in `models.rs`.

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cgroup_parent_is_a_plain_path() {
        for good in [
            "/kubepods",
            "/kubepods/burstable/pod0f0e0d0c-0000-4000-8000-000000000001",
            "/kubepods.slice/kubepods-burstable.slice",
            "/user_1@x+y",
        ] {
            assert_eq!(cgroup_parent(good).unwrap(), good);
        }
        for bad in [
            "",
            "/",
            "relative",
            "/a/../b",
            "/..",
            "/a/./b",
            "/a//b",
            "/a/",
            "/a b",
            "/a\nb",
            "/a\0b",
            // The form of the systemd driver of runc.
            "/system.slice:cave:1",
            // Would be read as an option somewhere.
            "/-a",
            "/ä",
        ] {
            let why = cgroup_parent(bad).unwrap_err().to_string();
            assert!(why.contains("cgroup"), "{bad:?}: {why}");
        }
        assert!(cgroup_parent(&format!("/{}", "a".repeat(5000))).is_err());
    }

    #[test]
    fn a_log_is_a_file_in_a_folder_that_is_there() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("pod");
        std::fs::create_dir(&folder).unwrap();
        log_path(&folder.join("0.log")).unwrap();
        // One that is there is continued.
        std::fs::write(folder.join("0.log"), "").unwrap();
        log_path(&folder.join("0.log")).unwrap();
        std::os::unix::fs::symlink("0.log", folder.join("link")).unwrap();
        std::fs::create_dir(folder.join("dir")).unwrap();
        for bad in [
            Path::new("0.log").to_path_buf(),
            Path::new("").to_path_buf(),
            Path::new("/").to_path_buf(),
            folder.join("../pod/0.log"),
            folder.join("no/0.log"),
            folder.join("0.log/x"),
            folder.join("dir"),
            folder.join("link"),
            folder.join("a\nb"),
        ] {
            let why = log_path(&bad).unwrap_err().to_string();
            assert!(why.contains("log"), "{bad:?}: {why}");
        }
    }

    /// An image names its stop signal the way Docker reads it.
    #[test]
    fn a_stop_signal_has_a_name_or_a_number() {
        for (name, number) in [
            (None, 15),
            (Some(""), 15),
            (Some("SIGTERM"), 15),
            (Some("TERM"), 15),
            (Some("sigquit"), 3),
            (Some("SIGWINCH"), 28),
            (Some("SIGUSR1"), 10),
            (Some("9"), 9),
            (Some("37"), 37),
            (Some("SIGRTMIN"), 34),
            (Some("SIGRTMIN+3"), 37),
            (Some("RTMAX-1"), 63),
            (Some("SIGRTMAX"), 64),
        ] {
            assert_eq!(stop_signal(name).unwrap(), number, "{name:?}");
        }
        for bad in [
            "SIGNOTHING",
            "0",
            "65",
            "-1",
            "+9",
            "SIGRTMIN+31",
            "SIGRTMIN-1",
            "SIGRTMAX+1",
            "SIGRTMAX-31",
            "SIGRTMIN+",
            "SIG",
            "15 ",
        ] {
            let why = stop_signal(Some(bad)).unwrap_err().to_string();
            assert!(why.contains("signal"), "{bad:?}: {why}");
        }
    }

    #[test]
    fn a_signal_is_a_number_the_kernel_knows() {
        assert_eq!(signal(1).unwrap(), 1);
        assert_eq!(signal(64).unwrap(), 64);
        for bad in [i32::MIN, -9, 0, 65, 137, i32::MAX] {
            assert!(signal(bad).is_err(), "{bad}");
        }
    }
}
