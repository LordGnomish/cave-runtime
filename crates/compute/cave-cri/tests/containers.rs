// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Containers that really run, from the pull of the image to the removal.
//!
//! These tests need root and an OCI runtime (`runc`, `crun` or `youki`).
//! Without them each says in one line that it is left out. Every test has
//! an engine with folders and a cgroup of its own, and checks at its end
//! that no mount, process or cgroup is left.

#![cfg(target_os = "linux")]
#![allow(dead_code)]

#[path = "common/layer.rs"]
mod layer;
#[path = "common/needs.rs"]
mod needs;
#[path = "common/registry.rs"]
mod registry;
#[path = "common/world.rs"]
mod world;

use cave_cri::error::CriError;
use cave_cri::log_v2::Stream;
use cave_cri::models::{
    Container, ContainerStatus, ContainerUpdate, Mount, MountType, NetworkMode, ResourceLimits,
    SecurityContext,
};
use cave_cri::runtime::ContainerEngine;
use layer::Layer;
use nix::sys::signal::{kill, Signal};
use nix::unistd::Pid;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use uuid::Uuid;
use world::{exec, options, shell_config, World};

/// Long enough that nobody waits for it by accident.
const LONG: Duration = Duration::from_secs(60);

// ── a whole life ────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_container_prints_and_ends_with_its_code() {
    let Some(world) = World::new("a_container_prints_and_ends_with_its_code").await else {
        return;
    };
    let engine = world.engine();
    // Entrypoint, command, environment and working directory of the image.
    let mut config = shell_config();
    config["Cmd"] = json!(["echo $FROM_IMAGE; pwd; echo oh dear >&2; exit 7"]);
    let image = world.image(config, vec![]).await;
    let mut request = world.request("");
    request.spec.args.clear();

    let made = engine.create(request, &image).await.unwrap();

    assert_eq!(made.status, ContainerStatus::Created);
    assert!(Path::new(&format!("/proc/{}", made.pid.unwrap())).exists());
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(world.lines(made.id, Stream::Stdout).await.is_empty());
    assert_eq!(engine.state(made.id).await.unwrap().status, made.status);

    engine.start(made.id).await.unwrap();
    let ended = engine.wait(made.id).await.unwrap();

    assert_eq!(ended.status, ContainerStatus::Stopped);
    assert_eq!((ended.exit_code, ended.signal), (Some(7), None));
    assert_eq!((ended.pid, ended.oom_killed), (None, false));
    assert_eq!(ended.message, None);
    let (started, finished) = (ended.started_at.unwrap(), ended.finished_at.unwrap());
    assert!(ended.created_at <= started && started <= finished);
    assert_eq!(world.lines(made.id, Stream::Stdout).await, ["yes", "/tmp"]);
    assert_eq!(world.lines(made.id, Stream::Stderr).await, ["oh dear"]);
    // What has ended stays that way.
    let again = engine.start(made.id).await.unwrap_err();
    assert!(matches!(again, CriError::InvalidState(_)), "{again}");
    engine.stop(made.id, LONG).await.unwrap();
    assert_eq!(engine.state(made.id).await.unwrap().exit_code, Some(7));

    let log = ended.log_path.clone();
    assert!(log.exists() && world.container_dir(made.id).exists());
    engine.remove(made.id, false).await.unwrap();

    assert!(engine.list().await.unwrap().is_empty());
    let gone = engine.state(made.id).await.unwrap_err();
    assert!(matches!(gone, CriError::NotFound(_)), "{gone}");
    assert!(!world.container_dir(made.id).exists() && !log.exists());
}

/// A command that is not in the image is an error of `create`, and nothing
/// stays behind.
#[tokio::test]
async fn a_program_that_is_not_there_is_an_error() {
    let Some(world) = World::new("a_program_that_is_not_there_is_an_error").await else {
        return;
    };
    let image = world.shell().await;
    let mut request = world.request("");
    request.spec.command = vec!["/bin/nothing-like-this".into()];

    let why = world.engine().create(request, &image).await.unwrap_err();

    assert!(why.to_string().contains("nothing-like-this"), "{why}");
    assert!(world.engine().list().await.unwrap().is_empty());
    let folders = std::fs::read_dir(world.dir.join("state/containers")).unwrap();
    assert_eq!(folders.count(), 0);
    assert_eq!(world.mounts(), Vec::<String>::new());
}

// ── apart from the computer ─────────────────────────────────────────────────

#[tokio::test]
async fn a_container_is_apart_from_the_computer() {
    let Some(world) = World::new("a_container_is_apart_from_the_computer").await else {
        return;
    };
    let image = world.shell().await;
    let namespaces = "for ns in mnt pid net uts ipc; do readlink /proc/self/ns/$ns; done";
    let of_this_computer = |ns: &str| {
        let link = std::fs::read_link(format!("/proc/self/ns/{ns}")).unwrap();
        link.to_str().unwrap().to_string()
    };

    let mut request = world.request(&format!(
        "echo $$; cat /proc/sys/kernel/hostname /etc/hostname; ls /proc/self/fd | grep -c ^[0-9]; \
         grep -c : /proc/net/dev; {namespaces}; ls /; if [ -e {} ]; then echo not apart; fi",
        world.dir.display()
    ));
    request.spec.hostname = Some("web-1".into());
    let lines = world.output(request, &image).await;

    assert_eq!(lines[..3], ["1", "web-1", "web-1"]);
    // `ls` has the folder open besides its input and its output.
    assert_eq!(lines[3], "4", "files of somebody else are open");
    assert_eq!(lines[4], "1", "there is an interface besides loopback");
    for (ns, line) in ["mnt", "pid", "net", "uts", "ipc"].iter().zip(&lines[5..]) {
        assert_ne!(*line, of_this_computer(ns));
    }
    let root = &lines[10..];
    assert!(root.contains(&"bin".to_string()) && root.contains(&"proc".to_string()));
    assert!(!root.contains(&"not apart".to_string()));
    assert!(
        !root.contains(&"root".to_string()),
        "the image has no /root"
    );

    // The network of the computer, if the pod asks for it, and only that.
    let mut request = world.request(namespaces);
    request.spec.network_mode = NetworkMode::Host;
    let lines = world.output(request, &image).await;
    for (ns, line) in ["mnt", "pid", "net", "uts", "ipc"].iter().zip(&lines) {
        assert_eq!(*line == of_this_computer(ns), *ns == "net", "{ns}");
    }
}

/// What the kernel says about the first process of a container.
#[tokio::test]
async fn a_container_has_the_user_and_the_rights_it_is_given() {
    let Some(world) = World::new("a_container_has_the_user_and_the_rights_it_is_given").await
    else {
        return;
    };
    let image = world.shell().await;
    let script =
        "id; grep -E '^(CapEff|CapBnd|NoNewPrivs|Seccomp):' /proc/self/status | tr -d '\\t'; \
                  touch /etc/x 2>/dev/null && echo wrote /etc || echo cannot write /etc; \
                  cat /etc/hosts >/dev/null && echo read hosts";

    // Open files as far as this program can give them.
    let (_, own) =
        nix::sys::resource::getrlimit(nix::sys::resource::Resource::RLIMIT_NOFILE).unwrap();
    let lines = world
        .output(world.request("ulimit -Hn; ulimit -Sn"), &image)
        .await;
    assert_eq!(
        lines,
        [own.min(524_288).to_string(), own.min(1024).to_string()]
    );

    // The names are those of the image, with the groups that has.
    let mut request = world.request(script);
    request.spec.user = Some("web".into());
    let lines = world.output(request, &image).await;
    assert_eq!(
        lines[0],
        "uid=1234(web) gid=1234(web) groups=1234(web),4321(media)"
    );
    // No capabilities without root, the default ones as the outer bound.
    assert_eq!(lines[1], "CapEff:0000000000000000");
    assert_eq!(lines[2], "CapBnd:00000000a80425fb");
    assert_eq!(lines[3..5], ["NoNewPrivs:1", "Seccomp:2"]);
    assert_eq!(lines[5..], ["cannot write /etc", "read hosts"]);

    // Root in the container, with fewer rights and a root file system that
    // only can be read.
    let mut request = world.request(script);
    request.security = SecurityContext {
        readonly_rootfs: true,
        capabilities_drop: vec!["ALL".into()],
        capabilities_add: vec!["NET_BIND_SERVICE".into()],
        ..Default::default()
    };
    let lines = world.output(request, &image).await;
    assert!(lines[0].starts_with("uid=0(root) gid=0(root)"), "{lines:?}");
    assert_eq!(
        lines[1..3],
        ["CapEff:0000000000000400", "CapBnd:0000000000000400"]
    );
    assert_eq!(lines[5..], ["cannot write /etc", "read hosts"]);

    // An image that says nothing runs as root.
    let mut request = world.request("exit 0");
    request.security.run_as_non_root = true;
    let why = world.engine().create(request, &image).await.unwrap_err();
    assert!(why.to_string().contains("root"), "{why}");
}

/// A pod and an image can say who a container runs as with a number. It is
/// the number the kernel gets, whoever has it as a name in the image.
#[tokio::test]
async fn a_number_is_a_user_and_not_a_name() {
    let Some(world) = World::new("a_number_is_a_user_and_not_a_name").await else {
        return;
    };
    let engine = world.engine();
    let files = || {
        let passwd = b"root:x:0:0::/:/bin/sh\n1000:x:0:0::/:/bin/sh\n";
        let group = b"root:x:0:\n2000:x:0:\n";
        Layer::new()
            .file("etc/passwd", passwd)
            .file("etc/group", group)
    };
    let image = world.image(shell_config(), vec![files()]).await;
    let mut config = shell_config();
    config["User"] = json!("1000:2000");
    let with_user = world.image(config, vec![files()]).await;

    let mut request = world.request("id -u; id -g");
    request.security.run_as_user = Some(1000);
    assert_eq!(world.output(request, &image).await, ["1000", "0"]);
    let request = world.request("id -u; id -g");
    assert_eq!(world.output(request, &with_user).await, ["1000", "2000"]);

    let id = world.start(world.request("exec sleep 1000"), &image).await;
    let mut request = exec(&["sh", "-c", "id -u; id -g"]);
    request.user = Some("1000:2000".into());
    let result = engine.exec(id, &request).await.unwrap();
    assert_eq!(result.stdout, "1000\n2000\n");
}

/// The mask of the capabilities that this program can give: those it has and
/// is allowed to have.
fn own_capabilities() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let mask = |name: &str| {
        let line = status
            .lines()
            .find_map(|line| line.strip_prefix(name))
            .unwrap();
        u64::from_str_radix(line.trim(), 16).unwrap()
    };
    mask("CapPrm:") & mask("CapBnd:")
}

/// A privileged container has what cave-runtime has itself, the devices of
/// the computer, and no filter. That is for its root: another user in it is
/// another user.
#[tokio::test]
async fn a_privileged_container_has_the_rights_of_this_program() {
    let name = "a_privileged_container_has_the_rights_of_this_program";
    let Some(world) = World::new(name).await else {
        return;
    };
    let image = world.shell().await;
    let script = "grep -E '^(Cap(Inh|Prm|Eff|Bnd|Amb)|NoNewPrivs|Seccomp):' /proc/self/status \
                  | tr -d '\\t'; [ -c /dev/kmsg ] && echo has the devices; \
                  [ -n \"$(head -c 9 /proc/interrupts)\" ] && echo sees the computer";
    let own = format!("{:016x}", own_capabilities());
    let none = "0".repeat(16);

    let mut request = world.request(script);
    request.security.privileged = true;
    let lines = world.output(request.clone(), &image).await;
    let expected = |has: &str| {
        let mut lines = vec![
            format!("CapInh:{none}"),
            format!("CapPrm:{has}"),
            format!("CapEff:{has}"),
            format!("CapBnd:{own}"),
            format!("CapAmb:{none}"),
        ];
        lines.extend(["NoNewPrivs:0", "Seccomp:0"].map(String::from));
        if Path::new("/dev/kmsg").exists() {
            lines.push("has the devices".into());
        }
        lines.push("sees the computer".into());
        lines
    };
    assert_eq!(lines, expected(&own));

    request.security.run_as_user = Some(1000);
    let lines = world.output(request, &image).await;
    assert_eq!(lines, expected(&none));
}

/// `ALL` is all that cave-runtime has, and nothing else of a privileged
/// container.
#[tokio::test]
async fn all_capabilities_can_be_added() {
    let Some(world) = World::new("all_capabilities_can_be_added").await else {
        return;
    };
    let image = world.shell().await;
    let mut request = world.request(
        "grep -E '^(CapEff|Seccomp):' /proc/self/status | tr -d '\\t'; \
         [ -c /dev/kmsg ] || echo no devices; \
         [ -n \"$(head -c 9 /proc/interrupts)\" ] || echo does not see the computer",
    );
    request.security.capabilities_add = vec!["ALL".into()];
    let lines = world.output(request.clone(), &image).await;
    assert_eq!(lines[0], format!("CapEff:{:016x}", own_capabilities()));
    assert_eq!(
        lines[1..],
        ["Seccomp:2", "no devices", "does not see the computer"]
    );

    // One by one they are all that is asked for.
    request.security.capabilities_drop = vec!["ALL".into()];
    request.security.capabilities_add = vec!["KILL".into()];
    let lines = world.output(request, &image).await;
    assert_eq!(lines[0], "CapEff:0000000000000020");
}

/// The folder of the log can be mounted in the container, which can put
/// there what it wants.
#[tokio::test]
async fn only_an_ordinary_file_is_read_as_a_log() {
    let name = "only_an_ordinary_file_is_read_as_a_log";
    let Some(world) = World::new(name).await else {
        return;
    };
    let (engine, image) = (world.engine(), world.shell().await);
    let log = world.dir.join("c.log");
    let mut request = world.request("echo here; exec sleep 1000");
    request.log_path = Some(log.clone());
    let id = world.start(request, &image).await;
    world.until_line(id, "here").await;

    std::fs::remove_file(&log).unwrap();
    nix::unistd::mkfifo(&log, nix::sys::stat::Mode::S_IRWXU).unwrap();
    let options = Default::default();
    let read = tokio::time::timeout(Duration::from_secs(10), engine.logs(id, &options)).await;
    if read.is_err() {
        // Let go whoever waits for it, or this test does not end.
        std::fs::write(&log, "").unwrap();
    }
    let why = read.expect("somebody waits").unwrap_err().to_string();
    assert!(why.ends_with("it is no ordinary file"), "{why}");

    // The container is no worse off.
    engine.stop(id, Duration::ZERO).await.unwrap();
    assert_eq!(engine.state(id).await.unwrap().signal, Some(9));
}

/// Names are looked up in files of the image. What is no ordinary file there
/// is not even opened, because opening a device can do something.
#[tokio::test]
async fn a_device_in_the_place_of_a_file_of_the_image_is_not_opened() {
    let name = "a_device_in_the_place_of_a_file_of_the_image_is_not_opened";
    let Some(world) = World::new(name).await else {
        return;
    };
    // Nothing on this computer has the number: opening it would say so.
    let device = Layer::new().entry(
        "etc/passwd",
        tar::EntryType::Char,
        0o644,
        (0, 0),
        b"",
        Some("250:99"),
        &[],
    );
    let image = world.image(shell_config(), vec![device]).await;
    let mut request = world.request("id");
    request.spec.user = Some("web".into());

    let why = world.engine().create(request, &image).await.unwrap_err();

    assert!(why.to_string().contains("ordinary file"), "{why}");
}

#[tokio::test]
async fn a_container_gets_its_mounts() {
    let Some(world) = World::new("a_container_gets_its_mounts").await else {
        return;
    };
    let image = world.shell().await;
    let shared = world.dir.join("shared");
    let read = world.dir.join("read-only");
    std::fs::create_dir(&shared).unwrap();
    std::fs::create_dir(&read).unwrap();
    std::fs::write(read.join("config"), "from outside\n").unwrap();
    let mount = |source: &Path, destination: &str, read_only, mount_type| Mount {
        source: source.into(),
        destination: destination.into(),
        read_only,
        mount_type,
        propagation: Default::default(),
    };
    let mut request = world.request(
        "cat /etc/app/config; echo from inside > /data/result; \
         touch /etc/app/x 2>/dev/null || echo read only; stat -f -c %T /scratch",
    );
    request.spec.mounts = vec![
        mount(&shared, "/data", false, MountType::Volume),
        mount(&read, "/etc/app", true, MountType::Bind),
        mount(Path::new(""), "/scratch", false, MountType::Tmpfs),
    ];

    let lines = world.output(request, &image).await;

    assert_eq!(lines, ["from outside", "read only", "tmpfs"]);
    let result = std::fs::read_to_string(shared.join("result")).unwrap();
    assert_eq!(result, "from inside\n");
}

/// Tells this program that it runs in a container.
const INSIDE: &str = "CAVE_CRI_TEST_INSIDE";

/// The default seccomp profile has to have what programs need that are
/// written today. This one is written in Rust: it is the test itself, with
/// threads, processes, files and the network.
#[tokio::test]
async fn a_rust_program_runs_with_the_default_profile() {
    let name = "a_rust_program_runs_with_the_default_profile";
    if std::env::var_os(INSIDE).is_some() {
        return inside().await;
    }
    let Some(world) = World::new(name).await else {
        return;
    };
    let image = world.shell().await;
    let program = std::env::current_exe().unwrap();
    let mut request = world.request("");
    request.spec.command = vec!["/test".into()];
    request.spec.args = [name, "--exact", "--nocapture"].map(String::from).into();
    request.spec.env.insert(INSIDE.into(), "1".into());
    request.spec.mounts = std::iter::once((program.clone(), PathBuf::from("/test")))
        .chain(
            world::libraries(&[program])
                .into_iter()
                .map(|l| (l.clone(), l)),
        )
        .map(|(source, destination)| Mount {
            source,
            destination,
            read_only: true,
            mount_type: MountType::Bind,
            propagation: Default::default(),
        })
        .collect();

    let lines = world.output(request, &image).await;

    assert!(
        lines.iter().any(|line| line.contains("all of it works")),
        "{lines:?}"
    );
}

async fn inside() {
    use rustix::io::Errno;
    use rustix::net::{socket, socketpair, AddressFamily, SocketFlags, SocketType};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    // Sockets of the ordinary families, and none to the computer around a
    // virtual machine or to the cryptography of the kernel.
    let refused = |family: u16| {
        let family = AddressFamily::from_raw(family);
        socket(family, SocketType::SEQPACKET, None).err() == Some(Errno::PERM)
    };
    for family in [3, 4, 5, 6, 11, 12, 19, 20, 23, 25, 34, 37, 38, 40, 46, 255] {
        assert!(refused(family), "{family}");
    }
    // Local, IPv4, IPv6 and netlink. The kernel may not have this kind of
    // socket for them, but it was asked.
    for family in [1, 2, 10, 16] {
        assert!(!refused(family), "{family}");
    }
    let pair = |family| {
        let flags = SocketFlags::empty();
        socketpair(family, SocketType::STREAM, flags, None).map(drop)
    };
    assert_eq!(pair(AddressFamily::UNIX), Ok(()));
    assert_eq!(pair(AddressFamily::VSOCK), Err(Errno::PERM));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        stream.write_all(b"hello").await.unwrap();
    });
    let mut text = String::new();
    let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
    stream.read_to_string(&mut text).await.unwrap();
    server.await.unwrap();
    let child = tokio::process::Command::new("/bin/sh")
        .args(["-c", "exit 4"])
        .status();
    assert_eq!(
        (text.as_str(), child.await.unwrap().code()),
        ("hello", Some(4))
    );
    let threads: Vec<_> = (0..4).map(|n| std::thread::spawn(move || n * n)).collect();
    let sum: u32 = threads
        .into_iter()
        .map(|thread| thread.join().unwrap())
        .sum();
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a");
    std::fs::write(&file, sum.to_string()).unwrap();
    std::fs::rename(&file, dir.path().join("b")).unwrap();
    let copied = std::fs::copy(dir.path().join("b"), &file).unwrap();
    assert_eq!((sum, copied), (14, 2));
    println!("\nall of it works");
}

/// Layers are shared, what a container writes is not.
#[tokio::test]
async fn what_a_container_writes_stays_in_it() {
    let Some(world) = World::new("what_a_container_writes_stays_in_it").await else {
        return;
    };
    let upper = Layer::new()
        .file("etc/.wh.from-the-base", b"")
        .file("etc/from-above", b"above\n");
    let image = world.image(shell_config(), vec![upper]).await;
    let script = "ls /etc; echo mine > /etc/from-above; echo x > /etc/new; cat /etc/from-above";
    for _ in 0..2 {
        let lines = world.output(world.request(script), &image).await;
        assert!(!lines.contains(&"from-the-base".to_string()), "{lines:?}");
        assert!(!lines.contains(&"new".to_string()), "{lines:?}");
        assert!(lines.contains(&"from-above".to_string()), "{lines:?}");
        assert_eq!(lines.last().unwrap(), "mine");
    }
}

// ── the end of a container ──────────────────────────────────────────────────

/// The signal is the one the image names, and `stop` does not wait longer
/// than the container takes.
#[tokio::test]
async fn stop_asks_with_the_signal_of_the_image_and_waits_no_longer_than_needed() {
    let name = "stop_asks_with_the_signal_of_the_image_and_waits_no_longer_than_needed";
    let Some(world) = World::new(name).await else {
        return;
    };
    let mut config = shell_config();
    config["StopSignal"] = json!("SIGUSR1");
    let image = world.image(config, vec![]).await;
    let script = "trap 'echo asked; exit 3' USR1; trap 'echo wrong signal; exit 4' TERM; \
                  echo ready; while :; do sleep 0.05; done";
    let id = world.start(world.request(script), &image).await;
    world.until_line(id, "ready").await;
    let begin = Instant::now();

    world.engine().stop(id, LONG).await.unwrap();

    assert!(begin.elapsed() < LONG / 2, "{:?}", begin.elapsed());
    let ended = world.engine().state(id).await.unwrap();
    assert_eq!(ended.status, ContainerStatus::Stopped);
    assert_eq!((ended.exit_code, ended.signal), (Some(3), None));
    assert_eq!(world.lines(id, Stream::Stdout).await, ["ready", "asked"]);
}

/// The first process of a container ignores a signal it has no handler for.
#[tokio::test]
async fn a_container_that_does_not_react_is_ended_after_the_grace_period() {
    let name = "a_container_that_does_not_react_is_ended_after_the_grace_period";
    let Some(world) = World::new(name).await else {
        return;
    };
    let image = world.shell().await;
    let request = world.request("echo ready; exec sleep 1000");
    let id = world.start(request, &image).await;
    world.until_line(id, "ready").await;
    let begin = Instant::now();

    let grace = Duration::from_millis(1200);
    world.engine().stop(id, grace).await.unwrap();

    assert!(begin.elapsed() >= grace && begin.elapsed() < LONG / 2);
    let ended = world.engine().state(id).await.unwrap();
    assert_eq!((ended.exit_code, ended.signal), (Some(137), Some(9)));
    assert!(!ended.oom_killed);
}

/// The kernel ends a container that wants more memory than it may have, and
/// it says so.
#[tokio::test]
async fn a_container_that_takes_too_much_memory_is_ended() {
    let Some(world) = World::new("a_container_that_takes_too_much_memory_is_ended").await else {
        return;
    };
    let image = world.shell().await;
    let mut request = world.request("x=$(head -c 300000000 /dev/zero | tr '\\0' x); echo survived");
    request.spec.resources.memory_limit = Some(32 * 1024 * 1024);

    let ended = world.run(request, &image).await;

    assert_eq!((ended.exit_code, ended.signal), (Some(137), Some(9)));
    assert!(ended.oom_killed);
    assert!(world.lines(ended.id, Stream::Stdout).await.is_empty());
}

#[tokio::test]
async fn signals_reach_a_running_container_only() {
    let Some(world) = World::new("signals_reach_a_running_container_only").await else {
        return;
    };
    let engine = world.engine();
    let image = world.shell().await;
    let script = "trap 'echo hup' HUP; trap 'exit 5' INT; echo ready; while :; do sleep 0.05; done";
    let made = engine.create(world.request(script), &image).await.unwrap();
    let id = made.id;
    assert!(engine.kill(id, 1).await.is_err(), "it does not run yet");
    engine.start(id).await.unwrap();
    world.until_line(id, "ready").await;
    for bad in [0, -1, 65, 1000] {
        assert!(engine.kill(id, bad).await.is_err(), "{bad} is no signal");
    }

    engine.kill(id, 1).await.unwrap();
    world.until_line(id, "hup").await;
    engine.kill(id, 2).await.unwrap();

    assert_eq!(engine.wait(id).await.unwrap().exit_code, Some(5));
    let why = engine.kill(id, 1).await.unwrap_err();
    assert!(matches!(why, CriError::InvalidState(_)), "{why}");
    let nobody = Uuid::new_v4();
    let why = engine.kill(nobody, 1).await.unwrap_err();
    assert!(matches!(why, CriError::NotFound(_)), "{why}");
}

#[tokio::test]
async fn a_paused_container_stands_still() {
    let Some(world) = World::new("a_paused_container_stands_still").await else {
        return;
    };
    let engine = world.engine();
    let image = world.shell().await;
    let script = "trap 'exit 6' TERM; echo ready; while :; do echo x; sleep 0.02; done";
    let id = world.start(world.request(script), &image).await;
    world.until_line(id, "ready").await;

    engine.pause(id).await.unwrap();
    assert_eq!(
        engine.state(id).await.unwrap().status,
        ContainerStatus::Paused
    );
    assert!(engine.pause(id).await.is_err() && engine.exec(id, &exec(&["id"])).await.is_err());
    tokio::time::sleep(Duration::from_millis(100)).await;
    let before = world.lines(id, Stream::Stdout).await.len();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(world.lines(id, Stream::Stdout).await.len(), before);
    engine.resume(id).await.unwrap();
    assert_eq!(
        engine.state(id).await.unwrap().status,
        ContainerStatus::Running
    );

    // Somebody who stands still can be asked to end, too.
    engine.pause(id).await.unwrap();
    engine.stop(id, LONG).await.unwrap();
    assert_eq!(engine.state(id).await.unwrap().exit_code, Some(6));
}

/// Every state allows some operations. The others are an error that says
/// what the container is doing, and change nothing.
#[tokio::test]
async fn what_a_state_does_not_allow_is_an_error() {
    let Some(world) = World::new("what_a_state_does_not_allow_is_an_error").await else {
        return;
    };
    let engine = world.engine();
    let image = world.shell().await;
    let refused = |id: Uuid| async move {
        let command = exec(&["id"]);
        let limits = ContainerUpdate {
            resources: Some(ResourceLimits::default()),
            labels: None,
        };
        let results = [
            ("start", engine.start(id).await),
            ("pause", engine.pause(id).await),
            ("resume", engine.resume(id).await),
            ("exec", engine.exec(id, &command).await.map(drop)),
            ("stats", engine.stats(id).await.map(drop)),
            ("processes", engine.processes(id).await.map(drop)),
            ("update", engine.update(id, &limits).await.map(drop)),
            ("checkpoint", engine.checkpoint(id).await.map(drop)),
            ("kill", engine.kill(id, 1).await),
        ];
        let refused = results
            .into_iter()
            .filter_map(|(name, result)| match result {
                Err(CriError::InvalidState(why)) => {
                    assert!(!why.is_empty());
                    Some(name)
                }
                // There are no checkpoints in any state.
                Err(CriError::Unsupported(_)) if name == "checkpoint" => None,
                Err(e) => panic!("{name}: {e}"),
                Ok(()) => None,
            });
        refused.collect::<Vec<_>>().join(" ")
    };

    let made = engine
        .create(world.request("exit 0"), &image)
        .await
        .unwrap();
    // `start` works, and it ends at once.
    assert!(engine.stop(made.id, LONG).await.is_err());
    engine.start(made.id).await.unwrap();
    engine.wait(made.id).await.unwrap();
    let all = "start pause resume exec stats processes update checkpoint kill";
    assert_eq!(refused(made.id).await, all);

    let script = "trap '' HUP; echo ready; while :; do sleep 0.05; done";
    let id = world.start(world.request(script), &image).await;
    world.until_line(id, "ready").await;
    let restored = engine.restore(id, Path::new("/no/such/folder")).await;
    assert!(matches!(restored, Err(CriError::InvalidState(_))));
    // `pause` works, and `resume` after it.
    assert_eq!(refused(id).await, "start");
    engine.pause(id).await.unwrap();
    // `resume` works, and what follows it.
    assert_eq!(refused(id).await, "start pause");
    assert_eq!(
        engine.state(id).await.unwrap().status,
        ContainerStatus::Running
    );
    engine.stop(id, Duration::ZERO).await.unwrap();

    let nobody = Uuid::new_v4();
    for result in [
        engine.start(nobody).await,
        engine.stop(nobody, LONG).await,
        engine.remove(nobody, true).await,
        engine.wait(nobody).await.map(drop),
        engine.stats(nobody).await.map(drop),
        engine.exec(nobody, &exec(&["id"])).await.map(drop),
        engine.logs(nobody, &Default::default()).await.map(drop),
        engine.processes(nobody).await.map(drop),
        engine.restore(nobody, Path::new("/")).await,
    ] {
        assert!(matches!(result, Err(CriError::NotFound(_))), "{result:?}");
    }
}

/// Removing what runs has to be meant.
#[tokio::test]
async fn a_running_container_is_removed_only_by_force() {
    let Some(world) = World::new("a_running_container_is_removed_only_by_force").await else {
        return;
    };
    let engine = world.engine();
    let image = world.shell().await;
    let id = world.start(world.request("exec sleep 1000"), &image).await;
    let pid = engine.state(id).await.unwrap().pid.unwrap();

    let why = engine.remove(id, false).await.unwrap_err();
    assert!(matches!(why, CriError::InvalidState(_)), "{why}");
    assert_eq!(
        engine.state(id).await.unwrap().status,
        ContainerStatus::Running
    );
    engine.remove(id, true).await.unwrap();

    assert!(engine.list().await.unwrap().is_empty());
    assert!(!Path::new(&format!("/proc/{pid}")).exists());

    // One that never started has nothing to lose.
    let made = engine
        .create(world.request("exit 0"), &image)
        .await
        .unwrap();
    engine.remove(made.id, false).await.unwrap();
    assert!(engine.list().await.unwrap().is_empty());
}

// ── commands in a container ─────────────────────────────────────────────────

#[tokio::test]
async fn a_command_runs_in_the_container() {
    let Some(world) = World::new("a_command_runs_in_the_container").await else {
        return;
    };
    let engine = world.engine();
    let image = world.shell().await;
    let mut request = world.request("echo inside > /tmp/mark; echo ready; exec sleep 1000");
    request.spec.user = Some("web".into());
    request.spec.env.insert("OF_THE_POD".into(), "1".into());
    let id = world.start(request, &image).await;
    world.until_line(id, "ready").await;

    let script = "cat mark; id -u; echo $FROM_IMAGE$OF_THE_POD$HERE; readlink /proc/1/ns/net; \
                  readlink /proc/self/ns/net; grep -E '^(NoNewPrivs|Seccomp):' /proc/self/status | tr -d '\\t'; \
                  echo problem >&2; exit 4";
    let mut request = exec(&["sh", "-c", script]);
    request.env.insert("HERE".into(), "2".into());
    let result = engine.exec(id, &request).await.unwrap();
    assert_eq!((result.exit_code, result.stderr.as_str()), (4, "problem\n"));
    let lines: Vec<&str> = result.stdout.lines().collect();
    assert_eq!(lines[..3], ["inside", "1234", "yes12"]);
    assert_eq!(lines[3], lines[4], "another network");
    assert_eq!(lines[5..], ["NoNewPrivs:1", "Seccomp:2"]);

    // User and folder of its own.
    let mut request = exec(&["sh", "-c", "id -u; id -g; pwd"]);
    request.user = Some("0:4321".into());
    request.working_dir = Some("/etc".into());
    let result = engine.exec(id, &request).await.unwrap();
    assert_eq!(result.stdout, "0\n4321\n/etc\n");

    // A signal, more of both outputs than a pipe holds, and no input.
    let result = engine.exec(id, &exec(&["sh", "-c", "kill -9 $$"])).await;
    assert_eq!(result.unwrap().exit_code, 137);
    let script = "head -c 300000 /dev/zero | tr '\\0' x >&2; head -c 300000 /dev/zero; cat";
    let result = engine.exec(id, &exec(&["sh", "-c", script])).await.unwrap();
    assert_eq!((result.exit_code, result.truncated), (0, false));
    assert_eq!(
        (result.stdout.len(), result.stderr.len()),
        (300_000, 300_000)
    );
    // Nobody else waits while a command runs, not even on the same thread.
    let mut steps = 0;
    let request = exec(&["sleep", "1"]);
    let slow = engine.exec(id, &request);
    tokio::pin!(slow);
    let result = loop {
        tokio::select! {
            result = &mut slow => break result.unwrap(),
            _ = tokio::time::sleep(Duration::from_millis(10)) => steps += 1,
        }
    };
    assert_eq!(result.exit_code, 0);
    assert!(
        steps >= 10,
        "only {steps} steps in {} ms",
        result.duration_ms
    );

    // What cannot be started is an error and not an exit code.
    let why = engine.exec(id, &exec(&["/no/such/program"])).await;
    assert!(matches!(&why, Err(CriError::Exec(_))), "{why:?}");
    // Nothing that looks like an option is one.
    let why = engine.exec(id, &exec(&["--help"])).await.unwrap_err();
    assert!(why.to_string().contains("--help"), "{why}");
    assert!(engine.exec(id, &exec(&[])).await.is_err());
    let mut request = exec(&["id"]);
    request.tty = true;
    let why = engine.exec(id, &request).await.unwrap_err();
    assert!(why.to_string().contains("terminal"), "{why}");
    request.tty = false;
    request.user = Some("nobody-here".into());
    assert!(engine.exec(id, &request).await.is_err());
}

/// A command has ended when its first process has. What that left running can
/// keep the output open for ever.
#[tokio::test]
async fn what_a_command_leaves_running_is_not_waited_for() {
    let Some(world) = World::new("what_a_command_leaves_running_is_not_waited_for").await else {
        return;
    };
    let engine = world.engine();
    let image = world.shell().await;
    let id = world.start(world.request("exec sleep 1000"), &image).await;

    let request = exec(&["sh", "-c", "sleep 777 & echo done; exit 6"]);
    let result = tokio::time::timeout(LONG / 2, engine.exec(id, &request)).await;

    let result = result.expect("it is waited for").unwrap();
    assert_eq!((result.exit_code, result.stdout.as_str()), (6, "done\n"));
    // It goes on: nobody asked for its end.
    let processes = engine.processes(id).await.unwrap().into_iter();
    let left: Vec<_> = processes
        .map(|p| p.command)
        .filter(|c| c == "sleep 777")
        .collect();
    assert_eq!(left.len(), 1);
}

/// Whoever stops waiting, a probe that takes too long for example, does not
/// leave the command behind.
#[tokio::test]
async fn a_command_ends_when_nobody_waits_for_it_any_more() {
    let Some(world) = World::new("a_command_ends_when_nobody_waits_for_it_any_more").await else {
        return;
    };
    let engine = world.engine();
    let image = world.shell().await;
    let id = world.start(world.request("exec sleep 1000"), &image).await;
    let count = || async { engine.processes(id).await.unwrap().len() };
    assert_eq!(count().await, 1);

    // With a process of its own that it waits for.
    let request = exec(&["sh", "-c", "sleep 777; echo later"]);
    let result = tokio::time::timeout(Duration::from_secs(2), engine.exec(id, &request)).await;

    assert!(result.is_err(), "{result:?}");
    let deadline = Instant::now() + LONG;
    while count().await != 1 {
        assert!(Instant::now() < deadline, "the command goes on");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

// ── numbers ─────────────────────────────────────────────────────────────────

#[tokio::test]
async fn limits_and_usage_are_those_of_the_cgroup() {
    let Some(world) = World::new("limits_and_usage_are_those_of_the_cgroup").await else {
        return;
    };
    let engine = world.engine();
    let image = world.shell().await;
    let mut request = world.request("echo ready; sleep 1000 & wait");
    request.spec.resources = ResourceLimits {
        cpu_shares: Some(512),
        cpu_quota: Some(50_000),
        memory_limit: Some(64 * 1024 * 1024),
        pids_limit: Some(20),
    };
    let id = world.start(request, &image).await;
    world.until_line(id, "ready").await;
    let value = |v2: &str, v1: &str| {
        let folders = world.cgroups();
        let mut files = folders.iter().flat_map(|dir| [dir.join(v2), dir.join(v1)]);
        let file = files.find(|file| file.exists()).unwrap();
        std::fs::read_to_string(file).unwrap().trim().to_string()
    };
    assert_eq!(value("memory.max", "memory.limit_in_bytes"), "67108864");
    assert_eq!(value("pids.max", "pids.max"), "20");

    let stats = engine.stats(id).await.unwrap();
    let usage = &stats.cgroup;
    assert!(usage.cpu_usage_usec > 0, "{stats:?}");
    assert!(usage.memory_current > 0 && usage.memory_current <= usage.memory_peak);
    assert_eq!(usage.pids_current, 2);
    let percent = stats.memory_percent.unwrap();
    assert!(percent > 0.0 && percent < 100.0, "{stats:?}");

    let mut commands: Vec<String> = engine
        .processes(id)
        .await
        .unwrap()
        .into_iter()
        .map(|process| {
            assert_eq!(process.user, "0");
            process.command
        })
        .collect();
    commands.sort();
    assert_eq!(
        commands,
        ["/bin/sh -c echo ready; sleep 1000 & wait", "sleep 1000"]
    );

    let update = ContainerUpdate {
        resources: Some(ResourceLimits {
            memory_limit: Some(96 * 1024 * 1024),
            pids_limit: Some(30),
            ..Default::default()
        }),
        labels: Some([("tier".to_string(), "front".to_string())].into()),
    };
    let updated = engine.update(id, &update).await.unwrap();
    assert_eq!(updated.spec.labels["tier"], "front");
    assert_eq!(value("memory.max", "memory.limit_in_bytes"), "100663296");
    assert_eq!(value("pids.max", "pids.max"), "30");

    engine.stop(id, Duration::ZERO).await.unwrap();
    assert!(engine.stats(id).await.is_err(), "nothing uses anything");
}

// ── after a restart ─────────────────────────────────────────────────────────

/// Tells the test program that it is the one that gets killed, and where
/// its folder is.
const ROLE: &str = "CAVE_CRI_TEST_ENDS_IN";

/// The whole program that started the containers is killed. They go on, and
/// the next one finds them the way they are.
#[tokio::test]
async fn containers_are_found_again_after_their_starter_was_killed() {
    let name = "containers_are_found_again_after_their_starter_was_killed";
    if let Some(dir) = std::env::var_os(ROLE) {
        return start_and_wait_for_the_end(&PathBuf::from(dir)).await;
    }
    let Some(mut world) = World::new(name).await else {
        return;
    };
    world.close();
    let ids = world.dir.join("ids.json");
    let starter = Starter::begin(name, &world.dir, &ids).await;
    let ids: Vec<Uuid> = serde_json::from_slice(&std::fs::read(ids).unwrap()).unwrap();
    drop(starter);
    let [created, running, ends] = ids[..] else {
        panic!("{ids:?}")
    };
    // One of them ends while nobody is there.
    std::fs::write(world.dir.join("shared/end"), "").unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;

    world.restart().await;

    let engine = world.engine();
    let mut found: Vec<Uuid> = engine.list().await.unwrap().iter().map(|c| c.id).collect();
    found.sort();
    let mut expected = ids.clone();
    expected.sort();
    assert_eq!(found, expected);
    let ended = engine.wait(ends).await.unwrap();
    assert_eq!((ended.exit_code, ended.message), (Some(8), None));
    assert!(ended.started_at.unwrap() < ended.finished_at.unwrap());
    assert_eq!(world.lines(ends, Stream::Stdout).await, ["ready", "alone"]);
    // The others can be used as before.
    assert_eq!(
        engine.state(created).await.unwrap().status,
        ContainerStatus::Created
    );
    engine.start(created).await.unwrap();
    assert_eq!(engine.wait(created).await.unwrap().exit_code, Some(9));
    let state = engine.state(running).await.unwrap();
    assert_eq!(state.status, ContainerStatus::Running);
    assert_eq!(state.spec.labels["app"], "test");
    let result = engine.exec(running, &exec(&["cat", "/tmp/mark"])).await;
    assert_eq!(result.unwrap().stdout, "mark\n");
    engine.stop(running, LONG).await.unwrap();
    assert_eq!(engine.state(running).await.unwrap().exit_code, Some(0));
}

/// This test program again, for the part of `test` that is killed. That
/// happens when this is dropped.
struct Starter(std::process::Child);

impl Starter {
    /// Start it and wait until it has written `file`.
    async fn begin(test: &str, dir: &Path, file: &Path) -> Self {
        let program = std::env::current_exe().unwrap();
        let mut command = std::process::Command::new(program);
        command
            .args([test, "--exact", "--nocapture"])
            .env(ROLE, dir);
        let mut starter = Self(command.stdout(std::process::Stdio::null()).spawn().unwrap());
        let deadline = Instant::now() + LONG;
        while !file.exists() {
            assert!(Instant::now() < deadline, "{file:?} was not written");
            assert_eq!(starter.0.try_wait().unwrap(), None, "it ended too early");
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        starter
    }
}

impl Drop for Starter {
    fn drop(&mut self) {
        self.0.kill().unwrap();
        self.0.wait().unwrap();
    }
}

/// Killed in the middle of making one container after the other, the
/// program leaves containers that can be used, and nothing else.
#[tokio::test]
async fn a_sudden_end_leaves_whole_containers_or_none() {
    let name = "a_sudden_end_leaves_whole_containers_or_none";
    if let Some(dir) = std::env::var_os(ROLE) {
        let dir = PathBuf::from(dir);
        let world = World::at(&dir).await;
        let image = world.shell().await;
        std::fs::write(dir.join("begun"), "").unwrap();
        loop {
            world.start(world.request("echo done"), &image).await;
            std::fs::write(dir.join("made-one"), "").unwrap();
        }
    }
    let Some(mut world) = World::new(name).await else {
        return;
    };
    let begun = world.dir.join("begun");
    let made_one = world.dir.join("made-one");
    let mut whole = 0;
    for round in 0..12 {
        world.close();
        // Once after the first one, however slow this computer is; then at
        // any moment. Making one takes a few hundred milliseconds.
        let sign = if round == 0 { &made_one } else { &begun };
        let starter = Starter::begin(name, &world.dir, sign).await;
        tokio::time::sleep(Duration::from_millis(37 * round)).await;
        drop(starter);
        std::fs::remove_file(&begun).unwrap();

        world.restart().await;

        let engine = world.engine();
        for container in engine.list().await.unwrap() {
            whole += 1;
            let id = container.id;
            if container.status == ContainerStatus::Created {
                engine.start(id).await.unwrap();
            }
            let ended = engine.wait(id).await.unwrap();
            assert_eq!((ended.exit_code, ended.message), (Some(0), None));
            assert_eq!(world.lines(id, Stream::Stdout).await, ["done"]);
            engine.remove(id, false).await.unwrap();
        }
        let left = (world.mounts(), world.processes(), world.cgroups());
        assert_eq!(left, (vec![], vec![], vec![]), "round {round}");
        let folders = std::fs::read_dir(world.dir.join("state/containers")).unwrap();
        assert_eq!(folders.count(), 0, "round {round}");
    }
    assert!(whole > 0, "it was always killed before the first one");
}

async fn start_and_wait_for_the_end(dir: &Path) {
    let world = World::at(dir).await;
    let image = world.shell().await;
    let shared = dir.join("shared");
    std::fs::create_dir(&shared).unwrap();
    let created = world
        .engine()
        .create(world.request("exit 9"), &image)
        .await
        .unwrap()
        .id;
    let mut request = world.request(
        "trap 'exit 0' TERM; echo mark > /tmp/mark; echo ready; while :; do sleep 0.05; done",
    );
    request.spec.labels.insert("app".into(), "test".into());
    let running = world.start(request, &image).await;
    let mut request = world
        .request("echo ready; while [ ! -e /shared/end ]; do sleep 0.05; done; echo alone; exit 8");
    request.spec.mounts = vec![Mount {
        source: shared,
        destination: "/shared".into(),
        read_only: true,
        mount_type: MountType::Bind,
        propagation: Default::default(),
    }];
    let ends = world.start(request, &image).await;
    world.until_line(running, "ready").await;
    world.until_line(ends, "ready").await;
    let ids = serde_json::to_vec(&[created, running, ends]).unwrap();
    std::fs::write(dir.join("ids.new"), ids).unwrap();
    std::fs::rename(dir.join("ids.new"), dir.join("ids.json")).unwrap();
    std::future::pending().await
}

/// A container is there from the moment its record is written. Without it,
/// cave-runtime ended while the container was made.
#[tokio::test]
async fn what_is_left_of_a_half_made_container_is_cleaned_up() {
    let name = "what_is_left_of_a_half_made_container_is_cleaned_up";
    let Some(mut world) = World::new(name).await else {
        return;
    };
    let image = world.shell().await;
    let half_made = world.start(world.request("exec sleep 1000"), &image).await;
    let whole = world.start(world.request("exec sleep 1000"), &image).await;
    let pid = world.engine().state(half_made).await.unwrap().pid.unwrap();
    std::fs::remove_file(world.container_dir(half_made).join("container.json")).unwrap();
    // And what other steps leave: an empty folder, one that was about to be
    // deleted, one that nobody made here.
    let empty = world.container_dir(Uuid::new_v4());
    std::fs::create_dir(&empty).unwrap();
    let removing = world.dir.join("state/containers/.removing-x");
    std::fs::create_dir_all(removing.join("upper")).unwrap();

    world.restart().await;

    let found = world.engine().list().await.unwrap();
    assert_eq!(found.iter().map(|c| c.id).collect::<Vec<_>>(), [whole]);
    assert!(!Path::new(&format!("/proc/{pid}")).exists());
    assert!(!world.container_dir(half_made).exists() && !empty.exists() && !removing.exists());
    assert_eq!(world.mounts().len(), 1, "{:?}", world.mounts());
}

/// A field of `/proc/<pid>/stat` behind the name: the state is the first.
fn stat_field(pid: u32, number: usize) -> String {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    let mut fields = stat.rsplit(')').next().unwrap().split_whitespace();
    fields.nth(number).unwrap().to_string()
}

/// The monitor of a container is the parent of its first process.
fn monitor_of(pid: u32) -> Pid {
    Pid::from_raw(stat_field(pid, 1).parse().unwrap())
}

/// A container that ends with the code 3 as soon as [`let_go`] says so.
const WAITS: &str = "echo ready; until [ -e /tmp/go ]; do sleep 0.02; done; echo last; exit 3";

/// Let a container with the script [`WAITS`] end, and wait until it has.
async fn let_go(world: &World, id: Uuid) {
    let pid = world.engine().state(id).await.unwrap().pid.unwrap();
    let touched = world.engine().exec(id, &exec(&["touch", "/tmp/go"])).await;
    assert_eq!(touched.unwrap().exit_code, 0);
    let process = format!("/proc/{pid}");
    while Path::new(&process).exists() && stat_field(pid, 0) != "Z" {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// Wait until everything is known about a container that has ended.
async fn whole_end(world: &World, id: Uuid) -> Container {
    let begin = Instant::now();
    loop {
        let ended = world.engine().wait(id).await.unwrap();
        if ended.message.is_none() || begin.elapsed() > LONG {
            return ended;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// How a container ended is written down by its monitor. If that takes
/// longer than usual, the container is shown without it, and all others are
/// shown as well.
#[tokio::test]
async fn a_monitor_that_stands_still_holds_up_nobody_else() {
    let name = "a_monitor_that_stands_still_holds_up_nobody_else";
    let Some(world) = World::new(name).await else {
        return;
    };
    let (engine, image) = (world.engine(), world.shell().await);
    let id = world.start(world.request(WAITS), &image).await;
    let other = world.start(world.request("exec sleep 1000"), &image).await;
    world.until_line(id, "ready").await;
    let monitor = monitor_of(engine.state(id).await.unwrap().pid.unwrap());

    kill(monitor, Signal::SIGSTOP).unwrap();
    let_go(&world, id).await;
    let found = tokio::time::timeout(LONG / 2, engine.list()).await;
    kill(monitor, Signal::SIGCONT).unwrap();

    let found = found.expect("everybody waits for one").unwrap();
    let [late, running] = &found[..] else {
        panic!("{found:?}");
    };
    assert_eq!((late.id, running.id), (id, other));
    assert_eq!(late.status, ContainerStatus::Stopped);
    assert_eq!((late.exit_code, late.pid), (None, None));
    assert!(
        late.message.as_ref().unwrap().contains("not yet"),
        "{late:?}"
    );
    assert_eq!(running.status, ContainerStatus::Running);

    let ended = whole_end(&world, id).await;
    assert_eq!((ended.exit_code, ended.message), (Some(3), None));
}

/// Whoever waits for the end hears of it all the same.
#[tokio::test]
async fn an_end_is_heard_though_the_monitor_stands_still() {
    let name = "an_end_is_heard_though_the_monitor_stands_still";
    let Some(world) = World::new(name).await else {
        return;
    };
    let (engine, image) = (world.engine(), world.shell().await);
    let id = world.start(world.request(WAITS), &image).await;
    world.until_line(id, "ready").await;
    let monitor = monitor_of(engine.state(id).await.unwrap().pid.unwrap());

    kill(monitor, Signal::SIGSTOP).unwrap();
    let_go(&world, id).await;
    let heard = tokio::time::timeout(LONG / 2, engine.wait(id)).await;
    kill(monitor, Signal::SIGCONT).unwrap();

    let heard = heard.expect("nobody hears of the end").unwrap();
    assert_eq!(heard.status, ContainerStatus::Stopped);
    let ended = whole_end(&world, id).await;
    assert_eq!((ended.exit_code, ended.message), (Some(3), None));
}

/// A disk that is busy holds a monitor up for a while. How the container ended
/// is worth that wait.
#[tokio::test]
async fn a_monitor_that_is_late_still_tells_how_it_ended() {
    let name = "a_monitor_that_is_late_still_tells_how_it_ended";
    let Some(world) = World::new(name).await else {
        return;
    };
    let (engine, image) = (world.engine(), world.shell().await);
    let id = world.start(world.request(WAITS), &image).await;
    world.until_line(id, "ready").await;
    let monitor = monitor_of(engine.state(id).await.unwrap().pid.unwrap());

    kill(monitor, Signal::SIGSTOP).unwrap();
    let_go(&world, id).await;
    let goes_on = async {
        tokio::time::sleep(Duration::from_secs(8)).await;
        kill(monitor, Signal::SIGCONT).unwrap();
    };
    let (heard, ()) = tokio::join!(engine.wait(id), goes_on);
    assert_eq!(heard.unwrap().exit_code, Some(3));
}

/// The log of a container can be on a disk of its own, and that can stand
/// still, like that of a server that is gone. The end of the container is
/// known all the same.
#[tokio::test]
async fn a_log_that_stands_still_does_not_hide_the_end() {
    /// Run a line of shell. Returns whether it worked.
    fn shell(line: String) -> bool {
        let call = std::process::Command::new("sh")
            .args(["-c", &line])
            .output();
        call.unwrap().status.success()
    }
    /// A disk in a file, which stands still or not.
    struct Disk(PathBuf);
    impl Disk {
        fn new(dir: &Path) -> Option<Self> {
            let (image, disk) = (dir.join("image"), dir.join("disk"));
            let (image, name) = (image.display(), disk.display());
            shell(format!(
                "command -v fsfreeze && truncate -s 32M {image} && mkfs.ext4 -q {image} \
                 && mkdir {name} && mount -o loop {image} {name}"
            ))
            .then(|| Self(disk))
        }
        fn stands_still(&self, still: bool) -> bool {
            let option = if still { "--freeze" } else { "--unfreeze" };
            shell(format!("fsfreeze {option} {}", self.0.display()))
        }
    }
    impl Drop for Disk {
        fn drop(&mut self) {
            self.stands_still(false);
            assert!(shell(format!("umount {}", self.0.display())) || std::thread::panicking());
        }
    }

    let name = "a_log_that_stands_still_does_not_hide_the_end";
    let Some(world) = World::new(name).await else {
        return;
    };
    let Some(disk) = Disk::new(&world.dir) else {
        needs::left_out(
            name,
            "it needs a disk in a file that can be made to stand still",
        );
        return;
    };
    let (engine, image) = (world.engine(), world.shell().await);
    let mut request = world.request(WAITS);
    request.log_path = Some(disk.0.join("c.log"));
    let id = world.start(request, &image).await;
    world.until_line(id, "ready").await;

    assert!(disk.stands_still(true));
    let_go(&world, id).await;
    let found = tokio::time::timeout(LONG / 2, engine.list()).await;
    assert!(disk.stands_still(false));

    let found = found.expect("everybody waits for one disk").unwrap();
    let late = &found[0];
    assert_eq!(late.status, ContainerStatus::Stopped);
    assert_eq!((late.exit_code, late.signal), (Some(3), None));
    assert!(
        late.finished_at.is_some() && late.message.is_some(),
        "{late:?}"
    );

    let ended = whole_end(&world, id).await;
    assert_eq!((ended.exit_code, ended.message), (Some(3), None));
    assert_eq!(world.lines(id, Stream::Stdout).await, ["ready", "last"]);
    engine.remove(id, false).await.unwrap();
}

/// Without its monitor a container goes on, but nobody sees how it ends.
/// That is said and not guessed.
#[tokio::test]
async fn an_end_that_nobody_saw_is_said_to_be_unknown() {
    let Some(world) = World::new("an_end_that_nobody_saw_is_said_to_be_unknown").await else {
        return;
    };
    let engine = world.engine();
    let image = world.shell().await;
    let id = world.start(world.request("exec sleep 1000"), &image).await;
    let monitor = monitor_of(engine.state(id).await.unwrap().pid.unwrap());
    kill(monitor, Signal::SIGKILL).unwrap();
    while Path::new(&format!("/proc/{monitor}/exe")).exists() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    let state = engine.state(id).await.unwrap();
    assert_eq!(state.status, ContainerStatus::Running, "{state:?}");
    assert!(state.message.unwrap().contains("monitor"));
    engine.stop(id, Duration::ZERO).await.unwrap();

    let state = engine.state(id).await.unwrap();
    assert_eq!(
        (state.status, state.exit_code),
        (ContainerStatus::Stopped, None)
    );
    assert!(state.message.unwrap().contains("unknown"));
}

/// The OCI runtime keeps what it knows in a folder below `/run`. If that is
/// lost while a container runs, nobody can be asked about it any more. It is
/// not waited for, the others are shown as before, and it can be removed.
#[tokio::test]
async fn a_container_the_oci_runtime_forgot_can_be_removed() {
    let Some(world) = World::new("a_container_the_oci_runtime_forgot_can_be_removed").await else {
        return;
    };
    let engine = world.engine();
    let image = world.shell().await;
    let lost = world.start(world.request("exec sleep 1000"), &image).await;
    let other = world.start(world.request("exec sleep 1000"), &image).await;
    let pid = engine.state(lost).await.unwrap().pid.unwrap();
    std::fs::remove_dir_all(world.dir.join("run/oci").join(lost.to_string())).unwrap();

    let state = tokio::time::timeout(LONG / 2, engine.state(lost)).await;
    let state = state.expect("it is waited for").unwrap();
    match &state.status {
        ContainerStatus::Failed(why) => assert!(why.contains("does not know"), "{why}"),
        status => panic!("{status:?}"),
    }
    assert_eq!(state.pid, Some(pid), "it still runs");
    let list = tokio::time::timeout(LONG / 2, engine.list()).await;
    let list = list.expect("it is waited for").unwrap();
    assert_eq!(list.iter().map(|c| c.id).collect::<Vec<_>>(), [lost, other]);
    assert_eq!(list[1].status, ContainerStatus::Running);

    engine.remove(lost, true).await.unwrap();

    assert!(!Path::new(&format!("/proc/{pid}")).exists());
    assert_eq!(engine.list().await.unwrap().len(), 1);
}

/// Two programs that look after the same containers would undo each other's
/// work.
#[tokio::test]
async fn one_engine_looks_after_a_folder() {
    let Some(world) = World::new("one_engine_looks_after_a_folder").await else {
        return;
    };
    let second = ContainerEngine::new(options(&world.dir));
    let why = second.check().await.unwrap_err();
    assert!(why.to_string().contains("another"), "{why}");
    assert!(second.list().await.is_err());
}

// ── at the same time ────────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn calls_at_the_same_time_do_not_cross() {
    let Some(world) = World::new("calls_at_the_same_time_do_not_cross").await else {
        return;
    };
    let engine = world.engine();
    let image = world.shell().await;
    let script = "trap 'exit 0' TERM; echo ready; while :; do sleep 0.05; done";
    let made = (0..6).map(|_| engine.create(world.request(script), &image));
    let made = futures(made).await;
    let ids: Vec<Uuid> = made.into_iter().map(|made| made.unwrap().id).collect();
    assert_eq!(engine.list().await.unwrap().len(), 6);

    for id in &ids[..3] {
        let started = futures((0..4).map(|_| engine.start(*id))).await;
        let worked = started.iter().filter(|result| result.is_ok()).count();
        assert_eq!(worked, 1, "{started:?}");
        world.until_line(*id, "ready").await;
        assert_eq!(world.lines(*id, Stream::Stdout).await, ["ready"]);
    }
    // Everybody wants the end of the first; it is there once.
    let id = ids[0];
    let stopped = futures((0..4).map(|_| engine.stop(id, LONG))).await;
    assert!(stopped.iter().all(|result| result.is_ok()), "{stopped:?}");
    let removed = futures((0..4).map(|_| engine.remove(id, false))).await;
    let worked = removed.iter().filter(|result| result.is_ok()).count();
    assert_eq!(worked, 1, "{removed:?}");
    assert_eq!(engine.list().await.unwrap().len(), 5);
}

async fn futures<F: std::future::Future>(all: impl Iterator<Item = F>) -> Vec<F::Output> {
    let mut all: Vec<_> = all.map(Box::pin).collect();
    let mut results: Vec<Option<F::Output>> = all.iter().map(|_| None).collect();
    std::future::poll_fn(|context| {
        for (future, result) in all.iter_mut().zip(&mut results) {
            if result.is_none() {
                if let std::task::Poll::Ready(value) = future.as_mut().poll(context) {
                    *result = Some(value);
                }
            }
        }
        match results.iter().all(Option::is_some) {
            true => std::task::Poll::Ready(()),
            false => std::task::Poll::Pending,
        }
    })
    .await;
    results.into_iter().flatten().collect()
}

// ── names from outside ──────────────────────────────────────────────────────

#[tokio::test]
async fn names_from_outside_stay_where_they_belong() {
    let Some(world) = World::new("names_from_outside_stay_where_they_belong").await else {
        return;
    };
    let engine = world.engine();
    let image = world.shell().await;
    let state = std::fs::metadata(world.dir.join("state/containers")).unwrap();
    let mode = std::os::unix::fs::PermissionsExt::mode(&state.permissions());
    assert_eq!(mode & 0o7777, 0o700, "for root only");

    for log in [
        "relative.log",
        "/",
        "/var/log/../../x",
        "/no/such/folder/x.log",
        "/tmp/a\nb",
    ] {
        let mut request = world.request("exit 0");
        request.log_path = Some(log.into());
        let why = engine.create(request, &image).await.unwrap_err();
        assert!(why.to_string().contains("log"), "{log:?}: {why}");
    }
    for parent in [
        "",
        "/",
        "relative",
        "/a/../../b",
        "/a//b",
        "/a/./b",
        "/a b\n",
        "/x:y:z",
    ] {
        let mut request = world.request("exit 0");
        request.cgroup_parent = Some(parent.into());
        let why = engine.create(request, &image).await.unwrap_err();
        assert!(why.to_string().contains("cgroup"), "{parent:?}: {why}");
    }
    assert!(engine.list().await.unwrap().is_empty());
    let folders = std::fs::read_dir(world.dir.join("state/containers")).unwrap();
    assert_eq!(folders.count(), 0);

    // The log of a caller is where it says, and stays when the container
    // is removed.
    let log = world.dir.join("pod.log");
    let mut request = world.request("echo hello");
    request.log_path = Some(log.clone());
    let ended = world.run(request, &image).await;
    assert_eq!(ended.log_path, log);
    engine.remove(ended.id, false).await.unwrap();
    let text = std::fs::read_to_string(&log).unwrap();
    assert!(text.ends_with(" stdout F hello\n"), "{text:?}");
}

// ── where there is nothing to run containers with ───────────────────────────

/// The other half of these tests: without root nothing is pretended.
#[tokio::test]
async fn without_root_there_is_an_error() {
    if nix::unistd::geteuid().is_root() {
        needs::left_out(
            "without_root_there_is_an_error",
            "it needs an ordinary user",
        );
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let engine = ContainerEngine::new(options(dir.path()));
    for result in [
        engine.check().await,
        engine.list().await.map(|_| ()),
        engine.start(Uuid::new_v4()).await,
        engine.state(Uuid::new_v4()).await.map(|_| ()),
    ] {
        let why = result.unwrap_err();
        assert!(why.to_string().contains("root"), "{why}");
    }
    assert!(!dir.path().join("state").exists(), "nothing is made");
}
