// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Names that come from outside and lead to a file, a cgroup or a signal.
//!
//! The ids of containers are not among them: they are made here. Mounts and
//! the names in the specification are checked where that is made
//! (`bundle.rs`), references of images in `models.rs`.

use crate::error::{CriError, CriResult};
use std::path::{Component, Path};

/// Check the cgroup below which a container gets its own: `/`, then folders
/// of letters, digits and `-_.@+` that do not begin with a dash.
pub(crate) fn cgroup_parent(path: &str) -> CriResult<&str> {
    let is_folder = |name: &str| {
        !matches!(name, "" | "." | "..")
            && name.len() <= 255
            && !name.starts_with('-')
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.@+".contains(&b))
    };
    match path.strip_prefix('/') {
        Some(folders) if path.len() <= 2048 && folders.split('/').all(is_folder) => Ok(path),
        _ => Err(CriError::Cgroup(format!(
            "{path:?} is no cgroup for a container: expected a path such as /kubepods/burstable"
        ))),
    }
}

/// Check the file a container is logged to: an absolute path in a folder
/// that is there. The file may be there too and is then continued.
pub(crate) fn log_path(path: &Path) -> CriResult<()> {
    let refuse = |why: &str| {
        Err(CriError::Runtime(format!(
            "{path:?} is no file for a log: {why}"
        )))
    };
    if !path.is_absolute() || path.components().any(|c| c == Component::ParentDir) {
        return refuse("it has to be an absolute path without `..`");
    }
    if !path
        .to_str()
        .is_some_and(|text| !text.contains(char::is_control))
    {
        return refuse("it is no text");
    }
    let (Some(folder), Some(_)) = (path.parent(), path.file_name()) else {
        return refuse("it has no name");
    };
    match std::fs::metadata(folder) {
        Ok(folder) if folder.is_dir() => {}
        Ok(_) => return refuse("it is not in a folder"),
        Err(e) => return refuse(&format!("its folder cannot be used: {e}")),
    }
    match std::fs::symlink_metadata(path) {
        Ok(file) if file.is_file() => Ok(()),
        Ok(_) => refuse("there is something else with this name"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => refuse(&e.to_string()),
    }
}

/// Check a variable for an environment. What stands behind a `=` in its name
/// was meant to be the value, which can be a secret: it is not repeated.
pub(crate) fn variable(name: &str, value: &str) -> CriResult<()> {
    let plain = name.split(['=', '\0']).next().unwrap_or("");
    if plain.is_empty() || plain != name || value.contains('\0') {
        return Err(CriError::Runtime(format!(
            "{plain:?} cannot be an environment variable: names have no `=`, and neither names nor \
             values a NUL byte"
        )));
    }
    Ok(())
}

/// Check the number of a signal.
pub(crate) fn signal(number: i32) -> CriResult<i32> {
    if (1..=64).contains(&number) {
        Ok(number)
    } else {
        Err(CriError::Runtime(format!(
            "{number} is no signal: they go from 1 to 64"
        )))
    }
}

/// The number of the signal an image wants to be asked with to end:
/// `SIGTERM`, `TERM`, `15`, `SIGRTMIN+3`; SIGTERM if it says nothing.
pub(crate) fn stop_signal(name: Option<&str>) -> CriResult<i32> {
    let Some(name) = name.filter(|name| !name.is_empty()) else {
        return Ok(15);
    };
    let unknown = || CriError::Image(format!("{name:?} is no signal to stop a container with"));
    if name.bytes().all(|b| b.is_ascii_digit()) {
        return name
            .parse()
            .ok()
            .and_then(|n| signal(n).ok())
            .ok_or_else(unknown);
    }
    let upper = name.to_ascii_uppercase();
    let short = upper.strip_prefix("SIG").unwrap_or(&upper);
    // The C library keeps the first two real-time signals for itself.
    let (first, last) = (34, 64);
    let (base, step) = match (short.strip_prefix("RTMIN"), short.strip_prefix("RTMAX")) {
        (Some(step), _) => (first, step),
        (_, Some(step)) => (last, step),
        _ => {
            return format!("SIG{short}")
                .parse::<nix::sys::signal::Signal>()
                .map(|signal| signal as i32)
                .map_err(|_| unknown())
        }
    };
    let digits = step.strip_prefix(['+', '-']).unwrap_or("0");
    let step = match (step.is_empty(), digits.parse::<i32>()) {
        (true, _) => 0,
        (false, Ok(n)) if digits.len() <= 2 && digits != step => {
            if step.starts_with('-') {
                -n
            } else {
                n
            }
        }
        _ => return Err(unknown()),
    };
    Some(base + step)
        .filter(|number| (first..=last).contains(number))
        .ok_or_else(unknown)
}

#[cfg(all(test, target_os = "linux"))]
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
