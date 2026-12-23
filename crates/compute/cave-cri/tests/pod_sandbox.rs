// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What the containers of a pod share: namespaces that are there before the
//! first container and stay until the pod is gone.
//!
//! These tests need root, and most of them an OCI runtime. Without them
//! each says in one line that it is left out.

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

use cave_cri::log_v2::Stream;
use cave_cri::models::{ContainerStatus, OciImage};
use cave_cri::pod_sandbox::{Namespace, PodSandbox, PodSandboxes, SandboxRequest};
use cave_cri::runtime::ContainerRequest;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::{Duration, Instant};
use uuid::Uuid;
use world::{exec, options, World};

fn sandbox(hostname: &str) -> SandboxRequest {
    SandboxRequest {
        hostname: hostname.into(),
        ..Default::default()
    }
}

struct Pods {
    sandboxes: PodSandboxes,
    world: World,
}

impl Pods {
    async fn new(test: &str) -> Option<Self> {
        let world = World::new(test).await?;
        let sandboxes = PodSandboxes::new(options(&world.dir));
        Some(Self { sandboxes, world })
    }

    async fn create(&self, request: SandboxRequest) -> PodSandbox {
        self.sandboxes.create(request).await.unwrap()
    }

    /// A container of the pod that runs `script`.
    fn request(&self, pod: &PodSandbox, script: &str) -> ContainerRequest {
        let mut request = self.world.request(script);
        request.sandbox_id = Some(pod.id);
        request.namespaces = pod.namespaces();
        if !pod.request.host_network {
            request.spec.hostname = Some(pod.request.hostname.clone());
        }
        request
    }

    async fn output(&self, pod: &PodSandbox, image: &OciImage, script: &str) -> Vec<String> {
        self.world.output(self.request(pod, script), image).await
    }

    /// Remove all containers and `pod`, and see that nothing is left.
    async fn end(self, pod: &PodSandbox) {
        for container in self.world.engine().list().await.unwrap() {
            let engine = self.world.engine();
            engine.remove(container.id, true).await.unwrap();
        }
        self.sandboxes.remove(pod.id).await.unwrap();
        assert!(self.sandboxes.list().await.unwrap().is_empty());
        assert_eq!(self.world.mounts(), Vec::<String>::new());
        assert_eq!(self.world.processes(), Vec::<String>::new());
    }
}

fn number_of(path: &Path) -> u64 {
    std::fs::metadata(path).unwrap().ino()
}

fn number_here(kind: &str) -> u64 {
    number_of(Path::new(&format!("/proc/self/ns/{kind}")))
}

const NAMESPACES: &str = "for n in net ipc uts pid; do readlink /proc/self/ns/$n; done";

#[tokio::test(flavor = "multi_thread")]
async fn containers_of_a_pod_share_network_ipc_and_name_but_not_processes() {
    let Some(pods) = Pods::new("containers_of_a_pod_share").await else {
        return;
    };
    let image = pods.world.shell().await;
    let pod = pods.create(sandbox("web-0")).await;
    // At the same time: the number of a namespace that is gone is used again.
    let long = pods.request(&pod, &format!("{NAMESPACES}; echo done; sleep 1000"));
    let long = pods.world.start(long, &image).await;
    pods.world.until_line(long, "done").await;
    let first = pods.world.lines(long, Stream::Stdout).await;
    let second = pods.output(&pod, &image, NAMESPACES).await;
    assert_eq!(first[..3], second[..3]);
    assert_ne!(first[3], second[3], "each has its own processes");
    for (kind, seen) in ["net", "ipc", "uts"].iter().zip(&first) {
        assert_ne!(*seen, format!("{kind}:[{}]", number_here(kind)));
    }
    let netns = pod.network_namespace().unwrap();
    assert_eq!(first[0], format!("net:[{}]", number_of(&netns)));
    let name = pods.output(&pod, &image, "uname -n; cat /etc/hostname");
    assert_eq!(name.await, ["web-0", "web-0"]);
    pods.end(&pod).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_loopback_interface_of_a_pod_is_up_and_the_only_one() {
    let Some(pods) = Pods::new("the_loopback_interface_of_a_pod").await else {
        return;
    };
    let image = pods.world.shell().await;
    let pod = pods.create(sandbox("lo")).await;
    let script = "cat /sys/class/net/lo/flags; ls /sys/class/net";
    assert_eq!(pods.output(&pod, &image, script).await, ["0x9", "lo"]);
    pods.end(&pod).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn shared_memory_is_shared_in_a_pod_and_with_nobody_else() {
    let Some(pods) = Pods::new("shared_memory_is_shared").await else {
        return;
    };
    let image = pods.world.shell().await;
    let pod = pods.create(sandbox("one")).await;
    let other = pods.create(sandbox("two")).await;
    pods.output(&pod, &image, "echo here > /dev/shm/note").await;
    let seen = pods.output(&pod, &image, "cat /dev/shm/note").await;
    assert_eq!(seen, ["here"]);
    let seen = pods.output(&other, &image, "ls /dev/shm | tr -d '\\n'");
    assert!(seen.await.is_empty());
    pods.sandboxes.remove(other.id).await.unwrap();
    pods.end(&pod).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_shared_process_namespace_has_an_init_that_outlives_the_containers() {
    let Some(pods) = Pods::new("a_shared_process_namespace").await else {
        return;
    };
    let image = pods.world.shell().await;
    let pod = pods
        .create(SandboxRequest {
            share_process_namespace: true,
            ..sandbox("shared")
        })
        .await;
    let engine = pods.world.engine();
    let long = pods.request(&pod, "echo ready; sleep 1000");
    let long = pods.world.start(long, &image).await;
    pods.world.until_line(long, "ready").await;
    // Both see each other, and neither is the first process.
    let script = "echo $$; cat /proc/[0-9]*/cmdline | tr '\\0' ' ' | grep -c 'sleep 1000'";
    let seen = pods.output(&pod, &image, script).await;
    assert_ne!(seen[0], "1");
    assert_ne!(seen[1], "0");
    // What loses its parent is collected when it ends.
    let script = "(sh -c 'sleep 0.2' &) ; exit 0";
    pods.output(&pod, &image, script).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let script = "cat /proc/[0-9]*/stat 2>/dev/null | grep -c ') Z ' ; true";
    let seen = pods.output(&pod, &image, script).await;
    assert_eq!(seen, ["0"]);
    // Ending one container leaves the other alone.
    let state = engine.state(long).await.unwrap();
    assert_eq!(state.status, ContainerStatus::Running);
    pods.end(&pod).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_a_container_leaves_running_in_a_shared_namespace_can_be_ended() {
    let Some(pods) = Pods::new("what_a_container_leaves_running").await else {
        return;
    };
    let image = pods.world.shell().await;
    let pod = pods
        .create(SandboxRequest {
            share_process_namespace: true,
            ..sandbox("left")
        })
        .await;
    let request = pods.request(&pod, "(sleep 1001 >/dev/null 2>&1 &) ; exit 3");
    let ended = pods.world.run(request, &image).await;
    assert_eq!(ended.exit_code, Some(3));
    let running = || {
        let entries = std::fs::read_dir("/proc").unwrap().flatten();
        let lines = entries.filter_map(|e| std::fs::read(e.path().join("cmdline")).ok());
        lines
            .filter(|line| line.ends_with(b"sleep\x001001\0"))
            .count()
    };
    // It is a moment before it has its own name.
    let begin = Instant::now();
    while running() != 1 {
        assert!(begin.elapsed() < Duration::from_secs(10));
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    pods.world.engine().end_leftovers(ended.id).await.unwrap();
    assert_eq!(running(), 0);
    pods.end(&pod).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pod_can_have_the_namespaces_of_the_computer() {
    let Some(pods) = Pods::new("a_pod_can_have_the_namespaces").await else {
        return;
    };
    let image = pods.world.shell().await;
    let pod = pods
        .create(SandboxRequest {
            host_network: true,
            host_ipc: true,
            host_pid: true,
            ..Default::default()
        })
        .await;
    assert_eq!(pod.network_namespace(), None);
    let seen = pods.output(&pod, &image, NAMESPACES).await;
    for (kind, seen) in ["net", "ipc", "uts", "pid"].iter().zip(&seen) {
        assert_eq!(*seen, format!("{kind}:[{}]", number_here(kind)));
    }
    pods.end(&pod).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn sysctls_are_those_of_the_pod_and_not_of_the_computer() {
    let Some(pods) = Pods::new("sysctls_are_those_of_the_pod").await else {
        return;
    };
    let image = pods.world.shell().await;
    let name = "/proc/sys/net/ipv4/ip_unprivileged_port_start";
    let here = std::fs::read_to_string(name).unwrap();
    let pod = pods
        .create(SandboxRequest {
            sysctls: vec![
                ("net.ipv4.ip_unprivileged_port_start".into(), "81".into()),
                ("kernel.shm_rmid_forced".into(), "1".into()),
            ],
            ..sandbox("sysctl")
        })
        .await;
    let script = format!("cat {name} /proc/sys/kernel/shm_rmid_forced");
    assert_eq!(pods.output(&pod, &image, &script).await, ["81", "1"]);
    assert_eq!(std::fs::read_to_string(name).unwrap(), here);
    pods.end(&pod).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sysctl_that_reaches_outside_of_the_pod_is_refused() {
    let Some(pods) = Pods::new("a_sysctl_that_reaches_outside").await else {
        return;
    };
    for (request, word) in [
        (("kernel.hostname", "x"), "kernel.hostname"),
        (("vm.swappiness", "1"), "vm.swappiness"),
        (("net/../kernel/panic", "1"), "panic"),
        (("net.ipv4.no_such_thing", "1"), "no_such_thing"),
    ] {
        let failed = pods.sandboxes.create(SandboxRequest {
            sysctls: vec![(request.0.into(), request.1.into())],
            ..sandbox("bad")
        });
        let why = failed.await.unwrap_err().to_string();
        assert!(why.contains(word), "{why}");
    }
    // One for the network makes no sense without a network of its own.
    let failed = pods.sandboxes.create(SandboxRequest {
        host_network: true,
        sysctls: vec![("net.ipv4.ip_unprivileged_port_start".into(), "81".into())],
        ..Default::default()
    });
    assert!(failed.await.is_err());
    assert!(pods.sandboxes.list().await.unwrap().is_empty());
    assert_eq!(pods.world.mounts(), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sandbox_is_found_again_and_a_half_made_one_is_removed() {
    let Some(mut pods) = Pods::new("a_sandbox_is_found_again").await else {
        return;
    };
    let image = pods.world.shell().await;
    let mut request = sandbox("again");
    request.share_process_namespace = true;
    request.labels.insert("pod".into(), "a".into());
    let pod = pods.create(request).await;
    let before = pods.output(&pod, &image, NAMESPACES).await;
    // A folder without its record is one that was cut off.
    let half = pods
        .world
        .dir
        .join("run/sandboxes")
        .join(Uuid::new_v4().to_string());
    std::fs::create_dir(&half).unwrap();

    pods.sandboxes = PodSandboxes::new(options(&pods.world.dir));
    let found = pods.sandboxes.list().await.unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!((found[0].id, found[0].ready), (pod.id, true));
    assert_eq!(found[0].request.labels["pod"], "a");
    assert!(!half.exists());
    let after = pods.output(&found[0], &image, NAMESPACES).await;
    assert_eq!(before, after);
    pods.end(&pod).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sandbox_whose_init_ended_is_not_ready_and_can_be_removed() {
    let Some(pods) = Pods::new("a_sandbox_whose_init_ended").await else {
        return;
    };
    let pod = pods
        .create(SandboxRequest {
            share_process_namespace: true,
            ..sandbox("gone")
        })
        .await;
    let init = pod.init.unwrap();
    let init = nix::unistd::Pid::from_raw(init as i32);
    nix::sys::signal::kill(init, nix::sys::signal::Signal::SIGKILL).unwrap();
    let begin = Instant::now();
    while pods.sandboxes.get(pod.id).await.unwrap().ready {
        assert!(begin.elapsed() < Duration::from_secs(10));
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    pods.end(&pod).await;
}

/// A service with file systems of its own (`PrivateTmp`) loses them when it is
/// started again: the files are there, and no namespaces any more.
#[tokio::test]
async fn a_sandbox_whose_files_are_no_namespaces_is_not_ready() {
    let test = "a_sandbox_whose_files_are_no_namespaces_is_not_ready";
    let Some(pods) = Pods::new(test).await else {
        return;
    };
    let pod = pods.create(sandbox("web")).await;
    let file = pod.network_namespace().unwrap();
    nix::mount::umount2(&file, nix::mount::MntFlags::MNT_DETACH).unwrap();
    assert!(file.exists());
    let found = pods.sandboxes.list().await.unwrap();
    assert_eq!(found.len(), 1);
    assert!(!found[0].ready);
    pods.end(&pod).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn removing_is_possible_twice_and_together_with_others() {
    let Some(pods) = Pods::new("removing_is_possible_twice").await else {
        return;
    };
    let made = (0..20).map(|n| pods.sandboxes.create(sandbox(&format!("pod-{n}"))));
    let made = futures_util::future::join_all(made).await;
    let ids: Vec<Uuid> = made.into_iter().map(|pod| pod.unwrap().id).collect();
    assert_eq!(pods.sandboxes.list().await.unwrap().len(), 20);
    let gone = ids.iter().chain(&ids).map(|id| pods.sandboxes.remove(*id));
    for gone in futures_util::future::join_all(gone).await {
        gone.unwrap();
    }
    assert!(pods.sandboxes.list().await.unwrap().is_empty());
    assert_eq!(pods.world.mounts(), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_command_in_a_container_is_in_the_namespaces_of_the_pod() {
    let Some(pods) = Pods::new("a_command_in_a_container_of_a_pod").await else {
        return;
    };
    let image = pods.world.shell().await;
    let pod = pods.create(sandbox("exec")).await;
    let request = pods.request(&pod, "sleep 1000");
    assert!(matches!(request.namespaces.network, Namespace::At(_)));
    let id = pods.world.start(request, &image).await;
    let engine = pods.world.engine();
    let command = exec(&["readlink", "/proc/self/ns/net"]);
    let seen = engine.exec(id, &command);
    let netns = pod.network_namespace().unwrap();
    let expected = format!("net:[{}]\n", number_of(&netns));
    assert_eq!(seen.await.unwrap().stdout, expected);
    pods.end(&pod).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_layers_nobody_needs_are_removed() {
    let Some(pods) = Pods::new("the_layers_nobody_needs").await else {
        return;
    };
    let engine = pods.world.engine();
    let kept = pods.world.shell().await;
    let more = layer::Layer::new().file("more", b"more\n");
    let other = pods.world.image(world::shell_config(), vec![more]).await;
    for image in [&kept, &other] {
        let ended = pods.world.run(pods.world.request("cat /more; true"), image);
        engine.remove(ended.await.id, true).await.unwrap();
    }
    let layers = pods.world.dir.join("state/layers/sha256");
    let count = || std::fs::read_dir(&layers).unwrap().count();
    assert_eq!(count(), 2);
    engine.keep_only(std::slice::from_ref(&kept)).await.unwrap();
    assert_eq!(count(), 1);
    let output = pods.world.output(pods.world.request("echo still"), &kept);
    assert_eq!(output.await, ["still"]);
    // The layers of a container that is there stay in any case.
    let id = pods
        .world
        .start(pods.world.request("sleep 1000"), &kept)
        .await;
    engine.keep_only(&[]).await.unwrap();
    assert_eq!(count(), 1);
    let state = engine.state(id).await.unwrap();
    assert_eq!(state.status, ContainerStatus::Running);
    let lines = pods.world.lines(id, Stream::Stdout).await;
    assert!(lines.is_empty());
}
