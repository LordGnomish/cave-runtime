// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What can be wrong around a pod network: programs that hang or fail, a disk
//! that is full, somebody else who changes things.

use crate::cni::{small_plugin, ADD, DEL};
use crate::node::{self, ask, ask_udp, in_ns, node_tests, run, Family, Node};
use crate::{ids, pod, pod_with_port, start};
use cave_net::pod_network::{AttachmentState, NetworkError, NodeNetwork, Pod, PortProtocol};
use serde_json::json;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Puts a script in front of a program that the network runs. In the script
/// `$real` is the program itself, and `$dir` a folder for its use.
fn stand_in(node: &Node, program: &str, script: &str) -> PathBuf {
    let dir = node.data_dir().join("front");
    std::fs::create_dir_all(&dir).unwrap();
    let path = std::env::var("PATH").unwrap();
    let real = path
        .split(':')
        .chain(["/usr/sbin", "/sbin"])
        .map(|d| PathBuf::from(d).join(program))
        .find(|p| p.is_file())
        .unwrap();
    let text = format!(
        "#!/bin/sh\nreal={}\ndir={}\n{script}\n",
        real.display(),
        dir.display()
    );
    std::fs::write(dir.join(program), text).unwrap();
    std::fs::set_permissions(dir.join(program), PermissionsExt::from_mode(0o755)).unwrap();
    // Each test has a process of its own.
    std::env::set_var("PATH", format!("{}:{path}", dir.display()));
    dir
}

/// Plugins that know the range of the node from a file of their own.
async fn a_range_from_elsewhere_is_not_given_out_by_two(node: &Node) {
    let net = node.open(&[]).await;
    start(node, &net, &pod("old")).await;
    drop(net);
    let add = "ip link add name cni0 type bridge; ip addr add 10.77.0.1/24 dev cni0; ip link set cni0 up; ip link add name v$id type veth peer name eth0 netns $CNI_NETNS && echo '{\"cniVersion\":\"1.0.0\",\"ips\":[{\"address\":\"10.77.0.2/24\"}]}'";
    let config = small_plugin(node, add, DEL, json!({}));
    let kept = ["old".to_string()];
    let net = NodeNetwork::open(config.clone(), &kept).await.unwrap();
    let ns = node.namespace("new");
    let error = net.attach(&pod("new"), &ns).await.unwrap_err();
    assert!(matches!(error, NetworkError::RangeOnBridge(_)), "{error}");
    assert!(!run("ip", &["-n", "new", "-o", "link"]).contains("eth0"));
    drop(net);
    // What the plugins leave on the node is no reason not to start.
    let net = NodeNetwork::open(config, &kept).await.unwrap();
    assert_eq!(ids(&net).await, ["old"]);
}

async fn plugins_do_not_need_tables_that_the_kernel_lacks(node: &Node) {
    let script = "case \"$*\" in *list*) exec $real \"$@\" ;; esac\ncat > $dir/text\nif grep -q inet $dir/text; then echo 'Operation not supported' >&2; exit 1; fi\nexec $real \"$@\" < $dir/text";
    stand_in(node, "nft", script);
    let config = small_plugin(node, ADD, DEL, json!({}));
    let net = NodeNetwork::open(config, &[]).await.unwrap();
    start(node, &net, &pod("a")).await;
}

/// Our tables with the numbers the kernel gave them, and the chains that
/// packets enter by. In a new table the chains are counted from one again, so
/// only the number of the table shows that it is another one.
pub fn entries() -> Vec<String> {
    let rules = run("nft", &["-a", "list", "ruleset"]);
    let lines: Vec<&str> = rules.lines().collect();
    let kept = lines
        .windows(2)
        .filter(|two| two[0].starts_with("table ") || two[1].contains(" hook "));
    kept.map(|two| two[0].trim().to_string()).collect()
}

async fn the_rules_are_changed_in_place(node: &Node) {
    let net = node.open(&[]).await;
    let before = entries();
    assert!(before.len() >= 4, "{before:?}");
    let rules = run("nft", &["list", "ruleset"]);
    start(node, &net, &pod_with_port("a", 8080, 80, PortProtocol::Tcp)).await;
    assert_eq!(entries(), before);
    net.repair().await.unwrap();
    assert_eq!(entries(), before);
    net.detach("a").await.unwrap();
    assert_eq!(entries(), before);
    assert_eq!(run("nft", &["list", "ruleset"]), rules);
    drop(net);
    let net = node.open(&[]).await;
    assert_eq!(entries(), before);
    // Also when somebody has added to the tables, or taken a part away.
    run("nft", &["add", "chain", "inet", "cave0_pods", "theirs"]);
    run("nft", &["flush", "set", "bridge", "cave0_pods", "hardware"]);
    let (a, ips) = start(node, &net, &pod("b")).await;
    let _server = node::serve(&a, Family::V4, 80);
    ask(node.own_ns(), ips[0], 80).unwrap();
}

async fn debug_names_the_network(node: &Node) {
    let more = json!({"setting": "in-the-configuration"});
    let config = small_plugin(node, ADD, DEL, more);
    let net = NodeNetwork::open(config, &[]).await.unwrap();
    start(node, &net, &pod("a")).await;
    let text = format!("{net:?}");
    assert!(text.contains("small"), "{text}");
    assert!(!text.contains("in-the-configuration"), "{text}");
}

async fn plugins_that_hang_do_not_keep_the_node_from_starting(node: &Node) {
    let config = small_plugin(node, ADD, DEL, json!({}));
    let net = NodeNetwork::open(config, &[]).await.unwrap();
    for n in 0..6 {
        let id = format!("p{n}");
        start(node, &net, &pod(&id)).await;
        node.drop_namespace(&id);
    }
    drop(net);
    let mut config = small_plugin(node, ADD, "exec sleep 60", json!({}));
    config.program_timeout = Duration::from_secs(1);
    let begin = Instant::now();
    let net = NodeNetwork::open(config, &[]).await.unwrap();
    assert!(
        begin.elapsed() < Duration::from_secs(3),
        "{:?}",
        begin.elapsed()
    );
    let list = net.list().await;
    assert_eq!(list.len(), 6);
    assert!(list.iter().all(|a| a.state == AttachmentState::Detaching));
    assert_eq!(net.warnings().await.len(), 6);
    // When they answer again, everything goes, and so do the notes.
    small_plugin(node, ADD, DEL, json!({}));
    net.retain(&[]).await.unwrap();
    assert_eq!(net.warnings().await, Vec::<String>::new());
}

/// A program of an earlier run that hangs is ended in the end.
async fn a_program_of_an_earlier_run_is_ended(node: &Node) {
    let scripts = node.data_dir().join("scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    let script = std::fs::File::create(scripts.join("0")).unwrap();
    rustix::fs::flock(&script, rustix::fs::FlockOperation::LockExclusive).unwrap();
    let mut hanging = Command::new("sleep")
        .arg("300")
        .stdin(Stdio::from(script))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut config = node::config(&node.data_dir());
    config.program_timeout = Duration::from_secs(1);
    NodeNetwork::open(config, &[]).await.unwrap();
    assert!(hanging.try_wait().unwrap().is_some());
}

async fn a_full_disk_leaves_no_half_pod(node: &Node) {
    // The first write of an attach works; `bridge` runs before the last one.
    let blocker = node.data_dir().join("pod-network.json.new");
    let script = format!("mkdir -p {}; exec $real \"$@\"", blocker.display());
    stand_in(node, "bridge", &script);
    let net = node.open(&[]).await;
    let ns = node.namespace("a");
    let web = pod_with_port("a", 8080, 80, PortProtocol::Tcp);
    let _server = node::serve(&ns, Family::V4, 80);
    net.attach(&web, &ns).await.unwrap_err();
    // Nothing leads to it, and its address is still taken.
    assert!(ask(node.outside(), node.address(Family::V4), 8080).is_err());
    assert!(!run("ip", &["-n", "a", "-o", "link"]).contains("eth0"));
    let list = net.list().await;
    assert_eq!(list[0].state, AttachmentState::Detaching);
    std::fs::remove_dir(&blocker).unwrap();
    net.detach("a").await.unwrap();
    assert!(net.list().await.is_empty());
}

async fn a_second_data_folder_does_not_take_the_bridge(node: &Node) {
    let net = node.open(&[]).await;
    let (a, ips) = start(node, &net, &pod("a")).await;
    let _server = node::serve(&a, Family::V4, 80);
    let other = tempfile::tempdir().unwrap();
    let error = NodeNetwork::open(node::config(other.path()), &[])
        .await
        .unwrap_err();
    assert!(
        matches!(error, NetworkError::ForeignInterface { .. }),
        "{error}"
    );
    ask(node.own_ns(), ips[0], 80).unwrap();
}

async fn a_bridge_that_was_deleted_gets_its_pods_back(node: &Node) {
    let net = node.open(&[]).await;
    let (a, ips) = start(node, &net, &pod("a")).await;
    let (b, _) = start(node, &net, &pod("b")).await;
    start(node, &net, &pod("c")).await;
    let _server = node::serve(&a, Family::V4, 80);
    run("ip", &["link", "del", "cave0"]);
    run("ip", &["-n", "c", "link", "del", "eth0"]);
    let warnings = net.warnings().await;
    assert!(
        warnings.iter().any(|w| w.contains("default/a")),
        "{warnings:?}"
    );
    net.repair().await.unwrap();
    ask(&b, ips[0], 80).unwrap();
    ask(node.own_ns(), ips[0], 80).unwrap();
    // One has lost its wire altogether, and is named.
    let warnings = net.warnings().await;
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("default/c"), "{warnings:?}");
    // The same after a restart.
    run("ip", &["link", "del", "cave0"]);
    drop(net);
    let _net = node.open(&["a", "b", "c"]).await;
    ask(&b, ips[0], 80).unwrap();
}

async fn a_datagram_port_that_moves_takes_its_clients_along(node: &Node) {
    if !node::installed("conntrack") {
        node::leave_out("trouble::a_datagram_port_that_moves_takes_its_clients_along: left out: the program conntrack is not installed");
        return;
    }
    let net = node.open(&[]).await;
    let (a, _) = start(node, &net, &pod_with_port("a", 5353, 53, PortProtocol::Udp)).await;
    let _at_a = node::serve_udp(&a, Family::V4, 53, "a");
    let client = in_ns(node.outside(), || node::udp_client(Family::V4));
    let address = node.address(Family::V4);
    assert_eq!(ask_udp(&client, address, 5353).unwrap(), "a");
    let moved = pod_with_port("a", 5354, 53, PortProtocol::Udp);
    net.attach(&moved, &a).await.unwrap();
    assert!(ask_udp(&client, address, 5353).is_err());
    let (b, _) = start(node, &net, &pod_with_port("b", 5353, 53, PortProtocol::Udp)).await;
    let _at_b = node::serve_udp(&b, Family::V4, 53, "b");
    assert_eq!(ask_udp(&client, address, 5353).unwrap(), "b");
}

/// The next pod with an address begins without the flows of the one before,
/// to it and from it, whatever ports were mapped.
async fn flows_of_a_pod_that_goes_are_forgotten(node: &Node) {
    if !node::installed("conntrack") {
        node::leave_out("trouble::flows_of_a_pod_that_goes_are_forgotten: left out: the program conntrack is not installed");
        return;
    }
    let mut config = node::config(&node.data_dir());
    config.pod_cidrs = vec!["10.77.0.0/29".parse().unwrap()];
    let net = NodeNetwork::open(config, &[]).await.unwrap();
    let in_other = |id: &str| Pod::new(id, "other", id, id);
    let (a, ips) = start(node, &net, &in_other("a")).await;
    let (b, ips_b) = start(node, &net, &pod("b")).await;
    let at_a = node::serve_udp(&a, Family::V4, 53, "a");
    let at_b = node::serve_udp(&b, Family::V4, 53, "b");
    let to_a = in_ns(&b, || node::udp_client(Family::V4));
    let from_a = in_ns(&a, || std::net::UdpSocket::bind(("0.0.0.0", 4000)).unwrap());
    assert_eq!(ask_udp(&to_a, ips[0], 53).unwrap(), "a");
    assert_eq!(ask_udp(&from_a, ips_b[0], 53).unwrap(), "b");
    // Now nothing is allowed there; what is open goes on.
    let state = serde_json::json!({"namespaces": [], "pods": [], "policies": [{
        "metadata": {"namespace": "other", "name": "none"},
        "spec": {"podSelector": {}, "policyTypes": ["Ingress", "Egress"]},
    }]});
    let state = serde_json::from_value(state).unwrap();
    net.apply_policies(state).await.unwrap();
    assert_eq!(ask_udp(&to_a, ips[0], 53).unwrap(), "a");
    assert_eq!(ask_udp(&from_a, ips_b[0], 53).unwrap(), "b");
    drop((at_a, from_a));
    net.detach("a").await.unwrap();
    let mut next = None;
    for n in 0..8 {
        let id = format!("n{n}");
        let (ns, new) = start(node, &net, &in_other(&id)).await;
        if new == ips {
            next = Some(ns);
            break;
        }
        net.detach(&id).await.unwrap();
    }
    let next = next.expect("a pod with the address of the first");
    let _servers = (node::serve_udp(&next, Family::V4, 53, "next"), at_b);
    let from_next = in_ns(&next, || {
        std::net::UdpSocket::bind(("0.0.0.0", 4000)).unwrap()
    });
    assert!(ask_udp(&to_a, ips[0], 53).is_err());
    assert!(ask_udp(&from_next, ips_b[0], 53).is_err());
}

fn flows_with(address: std::net::IpAddr) -> usize {
    let flows = run("conntrack", &["-L"]);
    let word = format!("={address} ");
    flows.lines().filter(|l| l.contains(&word)).count()
}

/// Flows end while they are looked through, and some versions of the program
/// stop there. Whatever else is wrong with it, pods go.
async fn conntrack_that_fails_keeps_no_pod(node: &Node) {
    if !node::installed("conntrack") {
        node::leave_out("trouble::conntrack_that_fails_keeps_no_pod: left out: the program conntrack is not installed");
        return;
    }
    let dir = stand_in(
        node,
        "conntrack",
        "say() { echo \"conntrack v1.4.7 (conntrack-tools): Operation failed: $1\" >&2; exit 1; }\n\
         [ \"$1\" = -D ] || exec $real \"$@\"\n\
         [ ! -e $dir/broken ] || say 'invalid parameters'\n\
         [ ! -e $dir/hang ] || exec sleep 60\n\
         echo x >> $dir/count\n\
         [ $(($(wc -l < $dir/count) % 3)) = 0 ] || say \"such conntrack doesn't exist\"\n\
         exec $real \"$@\"",
    );
    let mut config = node::config(&node.data_dir());
    config.program_timeout = Duration::from_secs(2);
    let net = NodeNetwork::open(config.clone(), &[]).await.unwrap();
    let (b, _) = start(node, &net, &pod("b")).await;
    let mut ips = Vec::new();
    for id in ["a", "c", "d", "e"] {
        let (ns, own) = start(node, &net, &pod(id)).await;
        let _server = node::serve(&ns, Family::V4, 80);
        let _udp = node::serve_udp(&ns, Family::V4, 53, id);
        // TCP and datagrams alike.
        ask(&b, own[0], 80).unwrap();
        let client = in_ns(&b, || node::udp_client(Family::V4));
        ask_udp(&client, own[0], 53).unwrap();
        assert!(flows_with(own[0]) >= 2);
        ips.push(own[0]);
    }
    net.detach("a").await.unwrap();
    assert_eq!(flows_with(ips[0]), 0);
    assert_eq!(net.warnings().await, Vec::<String>::new());

    std::fs::write(dir.join("broken"), "").unwrap();
    net.detach("c").await.unwrap();
    let warnings = net.warnings().await;
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("invalid parameters"), "{warnings:?}");
    drop(net);
    let net = NodeNetwork::open(config, &["b".into(), "d".into()]).await;
    let net = net.unwrap();
    assert_eq!(net.list().await.len(), 2);

    std::fs::remove_file(dir.join("broken")).unwrap();
    std::fs::write(dir.join("hang"), "").unwrap();
    let begin = Instant::now();
    net.detach("d").await.unwrap();
    net.detach("b").await.unwrap();
    assert!(begin.elapsed() < Duration::from_secs(4));
}

async fn a_missing_conntrack_is_named(node: &Node) {
    // An empty place where the program is, on this node only.
    for dir in ["/usr/sbin", "/usr/bin", "/sbin", "/bin"] {
        let program = PathBuf::from(dir).join("conntrack");
        if program.is_file() {
            let program = program.to_str().unwrap();
            run("mount", &["--bind", "/dev/null", program]);
        }
    }
    let net = node.open(&[]).await;
    assert_eq!(net.warnings().await, Vec::<String>::new());
    start(node, &net, &pod("a")).await;
    let warnings = net.warnings().await;
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("conntrack"), "{warnings:?}");
    net.detach("a").await.unwrap();
}

/// Somebody goes on sending to a pod that is not there after a restart.
async fn a_start_leaves_no_flows_of_pods_that_are_gone(node: &Node) {
    if !node::installed("conntrack") {
        node::leave_out("trouble::a_start_leaves_no_flows_of_pods_that_are_gone: left out: the program conntrack is not installed");
        return;
    }
    let net = node.open(&[]).await;
    let (_, ips) = start(node, &net, &pod("a")).await;
    let (b, _) = start(node, &net, &pod("b")).await;
    let policy = json!({"namespaces": [], "pods": [], "policies": [{
        "metadata": {"namespace": "other", "name": "none"}, "spec": {"podSelector": {}}}]});
    let policy = serde_json::from_value(policy).unwrap();
    net.apply_policies(policy).await.unwrap();
    drop(net);
    let stop = std::sync::atomic::AtomicBool::new(false);
    let net = std::thread::scope(|scope| {
        scope.spawn(|| {
            let client = in_ns(&b, || node::udp_client(Family::V4));
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let _ = client.send_to(b"?", (ips[0], 53));
            }
        });
        let runtime = tokio::runtime::Handle::current();
        let net = tokio::task::block_in_place(|| runtime.block_on(node.open(&["b"])));
        std::thread::sleep(Duration::from_millis(50));
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        net
    });
    assert_eq!(flows_with(ips[0]), 0);
    drop(net);
}

async fn a_firewall_that_rejects_at_the_end_is_named(node: &Node) {
    node::nft("table inet firewalld {\n chain filter_FORWARD {\n type filter hook forward priority 10; policy accept;\n ct state established accept\n iifname \"lo\" accept\n counter reject with icmpx type admin-prohibited\n }\n chain harmless {\n type filter hook forward priority 11; policy accept;\n tcp dport 23 drop\n }\n}\n");
    let net = node.open(&[]).await;
    let warnings = net.warnings().await;
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0].contains("inet firewalld filter_FORWARD"),
        "{warnings:?}"
    );
    assert!(!warnings[0].contains("  "), "{warnings:?}");
}

async fn an_address_of_the_node_is_not_for_a_pod(node: &Node) {
    run("ip", &["addr", "add", "10.77.0.2/32", "dev", "eth0"]);
    let config = node::config(&node.data_dir());
    let error = NodeNetwork::open(config, &[]).await.unwrap_err();
    assert!(
        matches!(error, NetworkError::RangeOverlaps { .. }),
        "{error}"
    );
    run("ip", &["addr", "del", "10.77.0.2/32", "dev", "eth0"]);
    // A route that only says where nothing is does not use the range.
    run("ip", &["route", "add", "unreachable", "10.0.0.0/8"]);
    node.open(&[]).await;
}

async fn a_hanging_program_is_tried_once_for_all_who_wait(node: &Node) {
    let dir = stand_in(
        node,
        "nft",
        "[ ! -e $dir/hang ] || exec sleep 60\nexec $real \"$@\"",
    );
    let mut config = node::config(&node.data_dir());
    config.program_timeout = Duration::from_secs(1);
    let net = NodeNetwork::open(config, &[]).await.unwrap();
    for n in 0..8 {
        node.namespace(&format!("p{n}"));
    }
    std::fs::write(dir.join("hang"), "").unwrap();
    let begin = Instant::now();
    let mut tasks = tokio::task::JoinSet::new();
    for n in 0..8 {
        let net = net.clone();
        tasks.spawn(async move {
            let id = format!("p{n}");
            let ns = PathBuf::from("/run/netns").join(&id);
            net.attach(&pod(&id), &ns).await.unwrap_err();
        });
    }
    tasks.join_all().await;
    assert!(
        begin.elapsed() < Duration::from_secs(5),
        "{:?}",
        begin.elapsed()
    );
    std::fs::remove_file(dir.join("hang")).unwrap();
    net.retain(&[]).await.unwrap();
    net.attach(&pod("p0"), &PathBuf::from("/run/netns/p0"))
        .await
        .unwrap();
}

async fn ports_that_no_plugin_maps_are_named(node: &Node) {
    let config = small_plugin(node, ADD, DEL, json!({}));
    let net = NodeNetwork::open(config, &[]).await.unwrap();
    assert_eq!(net.warnings().await, Vec::<String>::new());
    start(
        node,
        &net,
        &pod_with_port("web", 8080, 80, PortProtocol::Tcp),
    )
    .await;
    let warnings = net.warnings().await;
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("default/web"), "{warnings:?}");
}

async fn a_pipe_is_no_namespace(node: &Node) {
    let net = node.open(&[]).await;
    let pipe = node.data_dir().join("pipe");
    run("mkfifo", &[pipe.to_str().unwrap()]);
    let pod = pod("a");
    let patience = Duration::from_secs(5);
    let answer = tokio::time::timeout(patience, net.attach(&pod, &pipe)).await;
    // Or the test program would wait for the pipe at its end.
    let _somebody = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&pipe);
    answer.unwrap().unwrap_err();
}

node_tests! { once:
    a_range_from_elsewhere_is_not_given_out_by_two,
    plugins_do_not_need_tables_that_the_kernel_lacks,
    the_rules_are_changed_in_place,
    debug_names_the_network,
    plugins_that_hang_do_not_keep_the_node_from_starting,
    a_program_of_an_earlier_run_is_ended,
    a_full_disk_leaves_no_half_pod,
    a_second_data_folder_does_not_take_the_bridge,
    a_bridge_that_was_deleted_gets_its_pods_back,
    a_datagram_port_that_moves_takes_its_clients_along,
    flows_of_a_pod_that_goes_are_forgotten,
    conntrack_that_fails_keeps_no_pod,
    a_missing_conntrack_is_named,
    a_start_leaves_no_flows_of_pods_that_are_gone,
    a_firewall_that_rejects_at_the_end_is_named,
    an_address_of_the_node_is_not_for_a_pod,
    a_hanging_program_is_tried_once_for_all_who_wait,
    ports_that_no_plugin_maps_are_named,
    a_pipe_is_no_namespace,
}
