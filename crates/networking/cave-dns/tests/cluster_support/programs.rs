// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Released programs of Kubernetes, etcd and CoreDNS for tests. They are kept
//! in `target/test-programs`, or where `CAVE_TEST_PROGRAMS` says, and fetched
//! when they are not there. With `CI` set nothing is fetched.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;

pub struct Release {
    pub name: &'static str,
    url: &'static str,
    /// SHA-256 of what is at `url`.
    digest: &'static str,
    /// Where the program is in the archive, when it is in one.
    inside: Option<&'static str>,
}

pub const APISERVER: Release = Release {
    name: "kube-apiserver-1.38.0",
    url: "https://dl.k8s.io/v1.38.0/bin/linux/amd64/kube-apiserver",
    digest: "de50ec2634148f2682dd83842f5c601a37cca5a4ba76553b830019d6a9a8ef68",
    inside: None,
};

pub const KUBE_PROXY: Release = Release {
    name: "kube-proxy-1.38.0",
    url: "https://dl.k8s.io/v1.38.0/bin/linux/amd64/kube-proxy",
    digest: "fe2fac298536e4d09af40f3f9af7d874ba152f23afe68ae477cbea9316e443d2",
    inside: None,
};

pub const ETCD: Release = Release {
    name: "etcd-3.6.0",
    url: "https://github.com/etcd-io/etcd/releases/download/v3.6.0/etcd-v3.6.0-linux-amd64.tar.gz",
    digest: "42305b0dcbba7b6fdff0382d0c7b99c42026c88c44847a619ab58cde216725d9",
    inside: Some("etcd-v3.6.0-linux-amd64/etcd"),
};

pub const COREDNS: Release = Release {
    name: "coredns-1.15.0",
    url: "https://github.com/coredns/coredns/releases/download/v1.15.0/coredns_1.15.0_linux_amd64.tgz",
    digest: "2495c5b8f3fab6d0a336c397f1227b75406d86e6ec7125744a29df9e936ab8cd",
    inside: Some("coredns"),
};

fn folder() -> PathBuf {
    match std::env::var_os("CAVE_TEST_PROGRAMS") {
        Some(folder) => folder.into(),
        None => Path::new(env!("CARGO_TARGET_TMPDIR")).join("../test-programs"),
    }
}

fn run(command: &mut Command) -> Result<String, String> {
    let output = command
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("{:?}: {e}", command.get_program()))?;
    if !output.status.success() {
        let said = String::from_utf8_lossy(&output.stderr);
        return Err(format!("{:?}: {}", command.get_program(), said.trim()));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// The path of the program, or why it is not there.
pub fn get(release: &Release) -> Result<PathBuf, String> {
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    let _guard = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    if !cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        return Err(format!("{} is for Linux on x86-64", release.name));
    }
    let folder = folder();
    let program = folder.join(release.name);
    if program.is_file() {
        return Ok(program);
    }
    if std::env::var_os("CI").is_some() {
        return Err(format!(
            "{} is not there and CI fetches nothing",
            release.name
        ));
    }
    // Several test programs can run at a time, so each works in its own
    // folder and moves the finished file.
    let work = folder.join(format!("{}.{}", release.name, std::process::id()));
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let result = fetch(release, &work).and_then(|file| {
        run(Command::new("chmod").arg("755").arg(&file))?;
        std::fs::rename(&file, &program).map_err(|e| e.to_string())
    });
    let _ = std::fs::remove_dir_all(&work);
    result.map(|()| program)
}

fn fetch(release: &Release, work: &Path) -> Result<PathBuf, String> {
    let file = work.join("fetched");
    let args = ["-sSfL", "--retry", "3", "--max-time", "300", "-o"];
    run(Command::new("curl").args(args).arg(&file).arg(release.url))?;
    let sum = run(Command::new("sha256sum").arg(&file))?;
    if !sum.starts_with(release.digest) {
        return Err(format!("{} is not the file it should be", release.url));
    }
    match release.inside {
        None => Ok(file),
        Some(inside) => {
            let mut tar = Command::new("tar");
            run(tar.arg("xzf").arg(&file).arg("-C").arg(work).arg(inside))?;
            Ok(work.join(inside))
        }
    }
}

/// A program that runs until the value goes away.
pub struct Running {
    child: std::process::Child,
    pub log: PathBuf,
}

impl Running {
    pub fn start(command: &mut Command, log: PathBuf) -> Result<Self, String> {
        let file = std::fs::File::create(&log).map_err(|e| e.to_string())?;
        let child = command
            .stdin(Stdio::null())
            .stdout(file.try_clone().map_err(|e| e.to_string())?)
            .stderr(file)
            .spawn()
            .map_err(|e| format!("{:?}: {e}", command.get_program()))?;
        Ok(Self { child, log })
    }

    /// The end of what it said.
    pub fn said(&self) -> String {
        let text = std::fs::read_to_string(&self.log).unwrap_or_default();
        let lines: Vec<&str> = text.lines().collect();
        lines[lines.len().saturating_sub(15)..].join("\n")
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
