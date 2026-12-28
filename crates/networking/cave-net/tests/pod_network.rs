// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The pod network with real network namespaces, veth pairs and nftables.
//!
//! Every test runs in a node of its own: the test program starts itself again
//! in a new network and mount namespace, so nothing here touches the network
//! of the machine, and an ordinary user can run it where the kernel lets
//! users make namespaces. Where that is not possible the test says so in one
//! line. The node has an uplink `eth0` to a namespace called `outside`, which
//! knows no way back to the pods.

#![cfg(target_os = "linux")]

#[path = "pod_network/cni.rs"]
mod cni;
#[path = "pod_network/encryption.rs"]
mod encryption;
#[path = "pod_network/node.rs"]
mod node;
#[path = "pod_network/nodes.rs"]
mod nodes;
#[path = "pod_network/policies.rs"]
mod policies;
#[path = "pod_network/trouble.rs"]
mod trouble;

use cave_net::pod_network::{
    AttachmentState, NetworkError, NodeNetwork, NodeNetworkConfig, Pod, PortMapping, PortProtocol,
};
use node::{ask, ask_udp, in_ns, node_tests, run, try_run, Family, Node, Sniffer};
use std::collections::BTreeSet;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn pod(id: &str) -> Pod {
    Pod::new(id, "default", id, &format!("uid-{id}"))
}

fn pod_with_port(id: &str, host: u16, container: u16, protocol: PortProtocol) -> Pod {
    let mut pod = pod(id);
    pod.ports.push(PortMapping {
        host_ip: None,
        host_port: host,
        container_port: container,
        protocol,
    });
    pod
}

/// Attaches a pod in a namespace with the name of its id.
async fn start(node: &Node, net: &NodeNetwork, pod: &Pod) -> (PathBuf, Vec<IpAddr>) {
    let ns = node.namespace(&pod.container_id);
    let attachment = net.attach(pod, &ns).await.unwrap();
    assert_eq!(attachment.state, AttachmentState::Attached);
    (ns, attachment.pod_ips())
}

fn of(family: Family, addresses: &[IpAddr]) -> IpAddr {
    *addresses
        .iter()
        .find(|a| a.is_ipv4() == (family == Family::V4))
        .expect("an address of the family")
}

async fn ids(net: &NodeNetwork) -> Vec<String> {
    net.list()
        .await
        .iter()
        .map(|a| a.pod.container_id.clone())
        .collect()
}

async fn two_pods_reach_each_other(node: &Node, family: Family) {
    let net = node.open(&[]).await;
    let (a, a_ips) = start(node, &net, &pod("a")).await;
    let (b, b_ips) = start(node, &net, &pod("b")).await;
    let (a_ip, b_ip) = (of(family, &a_ips), of(family, &b_ips));
    let _at_a = node::serve(&a, family, 80);
    let _at_b = node::serve(&b, family, 80);
    // Each sees the true address of the other.
    assert_eq!(ask(&a, b_ip, 80).unwrap(), a_ip.to_string());
    assert_eq!(ask(&b, a_ip, 80).unwrap(), b_ip.to_string());
}

async fn a_pod_and_the_node_reach_each_other(node: &Node, family: Family) {
    let net = node.open(&[]).await;
    let (a, a_ips) = start(node, &net, &pod("a")).await;
    let a_ip = of(family, &a_ips);
    let _on_node = node::serve(node.own_ns(), family, 9000);
    let _in_pod = node::serve(&a, family, 80);
    for address in [node.address(family), node.gateway(family)] {
        assert_eq!(ask(&a, address, 9000).unwrap(), a_ip.to_string());
    }
    let seen = ask(node.own_ns(), a_ip, 80).unwrap();
    assert_eq!(seen, node.gateway(family).to_string());
    // Its own address and loopback work inside the pod as well.
    assert_eq!(ask(&a, a_ip, 80).unwrap(), a_ip.to_string());
    ask(&a, family.loopback(), 80).unwrap();
}

async fn a_pod_reaches_the_outside_with_the_address_of_the_node(node: &Node, family: Family) {
    let net = node.open(&[]).await;
    let (a, _) = start(node, &net, &pod("a")).await;
    let _server = node::serve(node.outside(), family, 80);
    let seen = ask(&a, node.outside_address(family), 80).unwrap();
    assert_eq!(seen, node.address(family).to_string());
}

async fn a_mapped_port_leads_to_the_pod(node: &Node, family: Family) {
    // Bridged frames go through the rules for routed packets, or do not,
    // depending on a setting that other programs change.
    for bridged_frames_filtered in ["0", "1"] {
        for file in ["bridge-nf-call-iptables", "bridge-nf-call-ip6tables"] {
            let path = Path::new("/proc/sys/net/bridge").join(file);
            if path.exists() {
                std::fs::write(path, bridged_frames_filtered).unwrap();
            }
        }
        let net = node.open(&[]).await;
        let (web, web_ips) = start(
            node,
            &net,
            &pod_with_port("web", 8080, 80, PortProtocol::Tcp),
        )
        .await;
        let (other, other_ips) = start(node, &net, &pod("other")).await;
        let _server = node::serve(&web, family, 80);
        let address = node.address(family);

        // From outside, with the true address of the client.
        let seen = ask(node.outside(), address, 8080).unwrap();
        assert_eq!(seen, node.outside_address(family).to_string());
        // From the node, from another pod and from the pod itself.
        ask(node.own_ns(), address, 8080).unwrap();
        // The pod sees which pod it is, not the node.
        let seen = ask(&other, address, 8080).unwrap();
        assert_eq!(seen, of(family, &other_ips).to_string());
        ask(&web, address, 8080).unwrap();
        ask(&other, of(family, &web_ips), 80).unwrap();
        // The port of the pod is not a port of the node.
        assert!(ask(node.outside(), address, 80).is_err());

        net.detach("web").await.unwrap();
        assert!(ask(node.outside(), address, 8080).is_err());
        net.detach("other").await.unwrap();
        node.drop_namespace("web");
        node.drop_namespace("other");
    }
}

async fn a_mapped_udp_port_follows_the_pod(node: &Node, family: Family) {
    let net = node.open(&[]).await;
    let address = node.address(family);
    let client = in_ns(node.outside(), || node::udp_client(family));
    // The same client goes on asking while one pod takes the place of another.
    assert!(ask_udp(&client, address, 5353).is_err());
    for id in ["first", "second"] {
        let (ns, _) = start(node, &net, &pod_with_port(id, 5353, 53, PortProtocol::Udp)).await;
        let _server = node::serve_udp(&ns, family, 53, id);
        if id == "second" && !node::installed("conntrack") {
            node::leave_out("a_mapped_udp_port_follows_the_pod: the second pod was left out: the program conntrack is not installed");
        } else {
            // Within a second: the pod is ready when `attach` returns.
            let answer = ask_udp(&client, address, 5353);
            assert_eq!(
                answer.ok().as_deref(),
                Some(id),
                "{:?}",
                net.warnings().await
            );
        }
        net.detach(id).await.unwrap();
        assert!(ask_udp(&client, address, 5353).is_err());
    }
}

async fn a_port_on_one_address_is_on_no_other(node: &Node, family: Family) {
    let net = node.open(&[]).await;
    let mut web = pod_with_port("web", 8080, 80, PortProtocol::Tcp);
    web.ports[0].host_ip = Some(node.address(family));
    let (ns, _) = start(node, &net, &web).await;
    let (other, _) = start(node, &net, &pod("other")).await;
    let _server = node::serve(&ns, family, 80);
    ask(node.outside(), node.address(family), 8080).unwrap();
    assert!(ask(&other, node.gateway(family), 8080).is_err());
}

async fn a_pod_does_not_see_the_traffic_of_others(node: &Node, family: Family) {
    let net = node.open(&[]).await;
    let (a, _) = start(node, &net, &pod("a")).await;
    let (b, b_ips) = start(node, &net, &pod("b")).await;
    let (c, _) = start(node, &net, &pod("c")).await;
    run("ip", &["-n", "c", "link", "set", "eth0", "promisc", "on"]);
    let b_ip = of(family, &b_ips);
    let _server = node::serve(&b, family, 80);
    let at_b = Sniffer::new(&b);
    let at_c = Sniffer::new(&c);
    ask(&a, b_ip, 80).unwrap();
    ask(node.own_ns(), b_ip, 80).unwrap();
    // Also when the bridge has no frame from b for a long time.
    run(
        "ip",
        &["link", "set", "cave0", "type", "bridge", "ageing_time", "0"],
    );
    ask(&a, b_ip, 80).unwrap();
    assert!(at_b.frames_with_port(80) > 0, "the listener works");
    assert_eq!(at_c.frames_with_port(80), 0);
    // Nor what a still sends to b when b is gone.
    let at_a = Sniffer::new(&a);
    net.detach("b").await.unwrap();
    assert!(ask(&a, b_ip, 80).is_err());
    assert!(at_a.frames_with_port(80) > 0, "a did send");
    assert_eq!(at_c.frames_with_port(80), 0);
}

/// What a pod says to its neighbours, too: it has one address of each kind.
async fn a_pod_answers_for_its_own_address_only(node: &Node, family: Family) {
    let net = node.open(&[]).await;
    let (a, _) = start(node, &net, &pod("a")).await;
    let (b, b_ips) = start(node, &net, &pod("b")).await;
    let (c, c_ips) = start(node, &net, &pod("c")).await;
    let b_ip = of(family, &b_ips);
    let nobody = match family {
        Family::V4 => "10.77.0.200",
        Family::V6 => "fd77::200",
    };
    // The kernel of the pod answers for an address that nobody has: with IPv4
    // for one it has anywhere, with IPv6 for one it is told to stand for.
    match family {
        Family::V4 => {
            run("ip", &["-n", "a", "addr", "add", nobody, "dev", "lo"]);
        }
        Family::V6 => {
            in_ns(&a, || {
                for (file, value) in [
                    ("conf/all/forwarding", "1"),
                    ("conf/eth0/proxy_ndp", "1"),
                    ("neigh/eth0/proxy_delay", "0"),
                ] {
                    let path = Path::new("/proc/sys/net/ipv6").join(file);
                    std::fs::write(path, value).unwrap();
                }
            });
            run(
                "ip",
                &["-n", "a", "neigh", "add", "proxy", nobody, "dev", "eth0"],
            );
        }
    }
    ask(node.own_ns(), nobody.parse().unwrap(), 80).unwrap_err();
    let known = run("ip", &["neigh", "show", nobody, "dev", "cave0"]);
    assert!(!known.contains("lladdr"), "{known}");

    let (Family::V6, IpAddr::V6(of_b), IpAddr::V6(of_c)) = (family, b_ip, of(family, &c_ips))
    else {
        return;
    };
    // By hand: the address of b, or of the gateway, is at the hardware of a.
    let _server = node::serve(&b, family, 80);
    let _on_node = node::serve(node.own_ns(), family, 9000);
    let at_a = Sniffer::new(&a);
    let IpAddr::V6(gateway) = node.gateway(family) else {
        unreachable!()
    };
    for (target, port) in [(of_b, 80), (gateway, 9000)] {
        ask(&c, target.into(), port).unwrap();
        let mut message = vec![136, 0, 0, 0, 0x20, 0, 0, 0];
        message.extend(target.octets());
        message.extend([2, 1, 0x0a, 0x58, 0x0a, 0x4d, 0, 2]);
        node::send_icmpv6(&a, of_c, &message);
        std::thread::sleep(Duration::from_millis(50));
        at_a.frames_with_port(port);
        ask(&c, target.into(), port).unwrap();
        assert_eq!(at_a.frames_with_port(port), 0);
    }
    // And no pod says that it is a router.
    let heard = node::Counter::new("heard", "icmpv6 type nd-router-advert");
    let everybody = "ff02::1".parse().unwrap();
    node::send_icmpv6(
        &a,
        everybody,
        &[134, 0, 0, 0, 64, 0, 7, 8, 0, 0, 0, 0, 0, 0, 0, 0],
    );
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(heard.count(), 0);
}

/// The filter by itself, without the help of other reasons to fail.
async fn frames_with_a_wrong_sender_do_not_reach_the_node(node: &Node, family: Family) {
    let net = node.open(&[]).await;
    let (a, a_ips) = start(node, &net, &pod("a")).await;
    let gateway = node.gateway(family);
    let _on_node = node::serve(node.own_ns(), family, 9000);
    // Only what begins a connection: the last packets of one that worked can
    // still be on their way.
    let begins = "tcp dport 9000 tcp flags & (syn | ack) == syn";
    let arrived = node::Counter::new("arrived", begins);
    let own = Some(of(family, &a_ips));
    node::ask_from(&a, own, gateway, 9000).unwrap();
    let before = arrived.count();
    assert!(before > 0);
    // The pod knows the way without asking, which a new hardware address makes
    // it forget.
    let neighbour = gateway.to_string();
    let set_hardware = |address: &str| {
        run(
            "ip",
            &["-n", "a", "link", "set", "eth0", "address", address],
        );
        let fixed = [
            "-n",
            "a",
            "neigh",
            "replace",
            &neighbour,
            "lladdr",
            "0a:58:0a:4d:00:01",
            "dev",
            "eth0",
            "nud",
            "permanent",
        ];
        run("ip", &fixed);
    };
    set_hardware("0a:58:0a:4d:00:c8");
    assert!(node::ask_from(&a, own, gateway, 9000).is_err());
    assert_eq!(arrived.count(), before, "another hardware address");
    set_hardware("0a:58:0a:4d:00:02");
    let (other, whole) = match family {
        Family::V4 => ("10.77.0.200", "10.77.0.200/32"),
        Family::V6 => ("fd77::200", "fd77::200/128"),
    };
    let mut add = vec!["-n", "a", "addr", "add", whole, "dev", "eth0"];
    if family == Family::V6 {
        add.push("nodad");
    }
    run("ip", &add);
    assert!(node::ask_from(&a, Some(other.parse().unwrap()), gateway, 9000).is_err());
    assert_eq!(arrived.count(), before, "another address");
}

/// A mapped port is a port of the node, and of nobody else.
async fn a_mapped_port_takes_only_what_is_for_the_node(node: &Node, family: Family) {
    let net = node.open(&[]).await;
    let (web, _) = start(
        node,
        &net,
        &pod_with_port("web", 8080, 80, PortProtocol::Tcp),
    )
    .await;
    let (other, _) = start(node, &net, &pod("other")).await;
    let _server = node::serve(&web, family, 80);
    // Another machine, where nobody listens on this port.
    let machine = node.outside_address(family);
    assert!(ask(&other, machine, 8080).is_err());
    assert!(ask(node.own_ns(), machine, 8080).is_err());
    // Loopback stays with the node.
    let loopback = family.loopback();
    let _own = node::serve(node.own_ns(), family, 8080);
    let seen = ask(node.own_ns(), loopback, 8080).unwrap();
    assert_eq!(seen, loopback.to_string());
    ask(node.outside(), node.address(family), 8080).unwrap();
}

async fn some_networks_see_the_address_of_the_pod(node: &Node, family: Family) {
    let mut config = node::config(&node.data_dir());
    config.no_masquerade_to = vec![
        "192.0.2.0/24".parse().unwrap(),
        "2001:db8::/64".parse().unwrap(),
    ];
    let net = NodeNetwork::open(config, &[]).await.unwrap();
    let (a, a_ips) = start(node, &net, &pod("a")).await;
    let _server = node::serve(node.outside(), family, 80);
    let a_ip = of(family, &a_ips);
    let (whole, via) = (a_ip.to_string(), node.address(family).to_string());
    run(
        "ip",
        &["-n", "outside", "route", "add", &whole, "via", &via],
    );
    let seen = ask(&a, node.outside_address(family), 80).unwrap();
    assert_eq!(seen, a_ip.to_string());
}

async fn what_a_pod_sends_goes_through_the_node(node: &Node, family: Family) {
    let net = node.open(&[]).await;
    let (a, _) = start(node, &net, &pod("a")).await;
    let (b, b_ips) = start(node, &net, &pod("b")).await;
    let b_ip = of(family, &b_ips);
    let _server = node::serve(&b, family, 80);
    ask(&a, b_ip, 80).unwrap();
    // Rules for routed packets see it, whatever is set for bridged frames.
    for file in ["bridge-nf-call-iptables", "bridge-nf-call-ip6tables"] {
        let path = Path::new("/proc/sys/net/bridge").join(file);
        if path.exists() {
            std::fs::write(path, "0").unwrap();
        }
    }
    node::nft("table inet probe {\n chain c {\n type filter hook forward priority 0;\n tcp dport 80 drop\n }\n}\n");
    assert!(ask(&a, b_ip, 80).is_err());
    // Also when a pod with the right to do so looks for a way around it.
    let range = match family {
        Family::V4 => "10.77.0.0/24",
        Family::V6 => "fd77::/64",
    };
    run("ip", &["-n", "a", "route", "replace", range, "dev", "eth0"]);
    let around = ask(&a, b_ip, 80);
    run("nft", &["delete", "table", "inet", "probe"]);
    assert!(around.is_err());
    // The kernel would tell the pod of a shorter way that there is not.
    run("ip", &["-n", "a", "route", "del", range, "dev", "eth0"]);
    let at_a = Sniffer::new(&a);
    for _ in 0..3 {
        ask(&a, b_ip, 80).unwrap();
    }
    assert_eq!(at_a.redirects(), 0);
}

async fn a_pod_sends_only_from_its_own_addresses(node: &Node, family: Family) {
    let net = node.open(&[]).await;
    let (a, a_ips) = start(node, &net, &pod("a")).await;
    let (b, b_ips) = start(node, &net, &pod("b")).await;
    let b_ip = of(family, &b_ips);
    let _server = node::serve(&b, family, 80);
    ask(&a, b_ip, 80).unwrap();

    // An address nobody gave to it.
    let (extra, prefix) = match family {
        Family::V4 => ("10.77.0.200", 32),
        Family::V6 => ("fd77::200", 128),
    };
    let with_prefix = format!("{extra}/{prefix}");
    let mut add = vec!["-n", "a", "addr", "add", &with_prefix, "dev", "eth0"];
    if family == Family::V6 {
        add.push("nodad");
    }
    run("ip", &add);
    // On another port: the end of the connection above may still be on its way.
    let _other = node::serve(&b, family, 81);
    let at_b = Sniffer::new(&b);
    assert!(node::ask_from(&a, Some(extra.parse().unwrap()), b_ip, 81).is_err());
    assert_eq!(at_b.frames_with_port(81), 0, "nothing of it arrives");
    let own = Some(of(family, &a_ips));
    node::ask_from(&a, own, b_ip, 80).unwrap();

    // The hardware address of another pod.
    run(
        "ip",
        &[
            "-n",
            "a",
            "link",
            "set",
            "eth0",
            "address",
            "0a:58:0a:4d:00:c8",
        ],
    );
    assert!(node::ask_from(&a, own, b_ip, 80).is_err());
}

node_tests! { both families:
    two_pods_reach_each_other,
    a_pod_and_the_node_reach_each_other,
    a_pod_reaches_the_outside_with_the_address_of_the_node,
    a_mapped_port_leads_to_the_pod,
    a_mapped_udp_port_follows_the_pod,
    a_port_on_one_address_is_on_no_other,
    a_pod_does_not_see_the_traffic_of_others,
    what_a_pod_sends_goes_through_the_node,
    a_pod_sends_only_from_its_own_addresses,
    a_pod_answers_for_its_own_address_only,
    frames_with_a_wrong_sender_do_not_reach_the_node,
    a_mapped_port_takes_only_what_is_for_the_node,
    some_networks_see_the_address_of_the_pod,
}

async fn attach_and_detach_can_be_called_twice(node: &Node) {
    let net = node.open(&[]).await;
    let ns = node.namespace("a");
    let web = pod_with_port("a", 8080, 80, PortProtocol::Tcp);
    let first = net.attach(&web, &ns).await.unwrap();
    let links = run("ip", &["-n", "a", "-o", "link"]);
    let second = net.attach(&web, &ns).await.unwrap();
    assert_eq!(first, second);
    assert_eq!(
        run("ip", &["-n", "a", "-o", "link"]),
        links,
        "nothing was made anew"
    );
    assert_eq!(net.list().await, [first]);

    // A second call brings the ports up to date.
    let _server = node::serve(&ns, Family::V4, 80);
    let moved = pod_with_port("a", 8081, 80, PortProtocol::Tcp);
    net.attach(&moved, &ns).await.unwrap();
    ask(node.outside(), node.address(Family::V4), 8081).unwrap();
    assert!(ask(node.outside(), node.address(Family::V4), 8080).is_err());

    net.detach("a").await.unwrap();
    assert!(!run("ip", &["-n", "a", "-o", "link"]).contains("eth0"));
    net.detach("a").await.unwrap();
    net.detach("never-seen").await.unwrap();
    assert!(net.list().await.is_empty());
}

async fn attach_repairs_what_was_broken(node: &Node) {
    let net = node.open(&[]).await;
    let (a, a_ips) = start(node, &net, &pod("a")).await;
    let (b, _) = start(node, &net, &pod("b")).await;
    let _server = node::serve(&a, Family::V4, 80);
    run("ip", &["-n", "a", "addr", "flush", "dev", "eth0"]);
    assert!(ask(&b, a_ips[0], 80).is_err());
    assert_eq!(net.attach(&pod("a"), &a).await.unwrap().pod_ips(), a_ips);
    // The other pod may still remember that nobody answered.
    node::wait_until("the pod is reached", || ask(&b, a_ips[0], 80).is_ok());
}

async fn repair_brings_back_rules_and_bridge_settings(node: &Node) {
    let net = node.open(&[]).await;
    let (a, _) = start(node, &net, &pod_with_port("a", 8080, 80, PortProtocol::Tcp)).await;
    let _server = node::serve(&a, Family::V4, 80);
    // What a restart of a firewall does.
    run("nft", &["flush", "ruleset"]);
    run("ip", &["link", "set", "cave0", "down"]);
    assert!(ask(node.outside(), node.address(Family::V4), 8080).is_err());
    net.repair().await.unwrap();
    ask(node.outside(), node.address(Family::V4), 8080).unwrap();
}

async fn a_pod_keeps_its_address_over_a_restart_of_the_program(node: &Node) {
    let net = node.open(&[]).await;
    let web = pod_with_port("a", 8080, 80, PortProtocol::Tcp);
    let (a, a_ips) = start(node, &net, &web).await;
    let before = net.list().await;
    let _server = node::serve(&a, Family::V4, 80);
    let open_connection = node::keep_open(node.outside(), node.address(Family::V4), 8080);
    drop(net);

    // The network goes on without the program.
    ask(node.outside(), node.address(Family::V4), 8080).unwrap();
    let net = node.open(&["a"]).await;
    open_connection.still_works();
    assert_eq!(net.list().await, before);
    ask(node.outside(), node.address(Family::V4), 8080).unwrap();
    let (_, b_ips) = start(node, &net, &pod("b")).await;
    assert_ne!(a_ips, b_ips);
    assert_eq!(net.attach(&web, &a).await.unwrap().pod_ips(), a_ips);
    net.detach("a").await.unwrap();
    assert_eq!(ids(&net).await, ["b"]);
}

async fn a_pod_whose_namespace_was_made_anew_keeps_its_address(node: &Node) {
    let net = node.open(&[]).await;
    let (_, ips) = start(node, &net, &pod("a")).await;
    node.drop_namespace("a");
    let (a, again) = start(node, &net, &pod("a")).await;
    assert_eq!(ips, again);
    ask(&a, node.gateway(Family::V4), 1).unwrap_err();
    let _on_node = node::serve(node.own_ns(), Family::V4, 9000);
    ask(&a, node.gateway(Family::V4), 9000).unwrap();
    // And a pod whose namespace is gone can be detached.
    node.drop_namespace("a");
    net.detach("a").await.unwrap();
    assert!(net.list().await.is_empty());
}

async fn after_a_crash_only_the_running_pods_are_left(node: &Node) {
    let net = node.open(&[]).await;
    let (a, a_ips) = start(node, &net, &pod("a")).await;
    start(node, &net, &pod_with_port("b", 8080, 80, PortProtocol::Tcp)).await;
    start(node, &net, &pod("c")).await;
    node.drop_namespace("c");
    drop(net);
    // An interface that nobody took note of.
    run(
        "ip",
        &[
            "link",
            "add",
            "cave0p0a4d00fa",
            "master",
            "cave0",
            "type",
            "veth",
        ],
    );

    let net = node.open(&["a", "never-attached"]).await;
    assert_eq!(ids(&net).await, ["a"]);
    let ports = run("ip", &["-o", "link", "show", "master", "cave0"]);
    assert_eq!(ports.lines().count(), 1, "{ports}");
    assert!(!run("nft", &["list", "ruleset"]).contains("8080"));
    let _server = node::serve(&a, Family::V4, 80);
    let (d, _) = start(node, &net, &pod("d")).await;
    ask(&d, a_ips[0], 80).unwrap();
}

async fn a_program_killed_at_any_moment_leaves_nothing_behind(node: &Node) {
    for n in 0..NAMESPACES {
        node.namespace(&format!("k{n}"));
    }
    let before = node.snapshot();
    for round in 0..12u64 {
        let mut child = node::start_again("the_program_that_is_killed", &node.data_dir());
        std::thread::sleep(Duration::from_millis(40 + 35 * round));
        child.kill().unwrap();
        child.wait().unwrap();
        let net = node.open(&[]).await;
        assert!(net.list().await.is_empty());
        let ports = run("ip", &["-o", "link", "show", "master", "cave0"]);
        assert_eq!(ports, "", "round {round}");
        net.remove().await.unwrap();
        node.assert_as(&before, &format!("round {round}"));
    }
}

const NAMESPACES: u16 = 30;

/// Not a test of its own: `a_program_killed_at_any_moment_leaves_nothing_behind`
/// starts it on the node and stops it at some moment.
#[test]
fn the_program_that_is_killed() {
    let Some(data_dir) = node::started_again() else {
        return;
    };
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let net = NodeNetwork::open(node::config(&data_dir), &[])
            .await
            .unwrap();
        for n in (0..NAMESPACES).cycle() {
            let id = format!("k{n}");
            let ns = Path::new("/run/netns").join(&id);
            // What stayed from the last time round goes now.
            net.detach(&id).await.unwrap();
            let pod = pod_with_port(&id, 10_000 + n, 80, PortProtocol::Tcp);
            net.attach(&pod, &ns).await.unwrap();
            if n % 2 == 0 {
                net.detach(&id).await.unwrap();
            }
        }
    });
}

async fn nothing_is_left_behind(node: &Node) {
    let before = node.snapshot();
    let net = node.open(&[]).await;
    for id in ["a", "b"] {
        start(node, &net, &pod(id)).await;
    }
    let error = net.remove().await.unwrap_err();
    assert!(
        matches!(error, NetworkError::StillInUse { pods: 2 }),
        "{error}"
    );
    for id in ["a", "b"] {
        net.detach(id).await.unwrap();
        node.drop_namespace(id);
    }
    net.remove().await.unwrap();
    node.assert_as(&before, "");
    let ns = node.namespace("late");
    let error = net.attach(&pod("late"), &ns).await.unwrap_err();
    assert!(matches!(error, NetworkError::Removed), "{error}");
}

async fn a_failed_attach_leaves_nothing_behind(node: &Node) {
    let net = node.open(&[]).await;
    let before = node.snapshot();
    let missing = Path::new("/run/netns/nowhere");
    let error = net.attach(&pod("a"), missing).await.unwrap_err();
    assert!(error.to_string().contains("/run/netns/nowhere"), "{error}");
    let plain_file = node.data_dir().join("plain");
    std::fs::write(&plain_file, "").unwrap();
    net.attach(&pod("a"), &plain_file).await.unwrap_err();
    // The network of the node itself is not one for a pod.
    let error = net.attach(&pod("a"), node.own_ns()).await.unwrap_err();
    assert!(error.to_string().contains("node itself"), "{error}");
    node.assert_as(&before, "");

    let ns = node.namespace("a");
    run("ip", &["-n", "a", "link", "add", "eth0", "type", "veth"]);
    let before = node.snapshot();
    let error = net.attach(&pod("a"), &ns).await.unwrap_err();
    assert!(error.to_string().contains("eth0"), "{error}");
    node.assert_as(&before, "");
    assert!(run("ip", &["-n", "a", "-o", "link"]).contains("eth0"));
    assert!(net.list().await.is_empty());
}

async fn a_used_up_range_is_an_error_and_a_freed_address_is_used(node: &Node) {
    let mut config = node::config(&node.data_dir());
    config.pod_cidrs = vec!["10.77.0.0/29".parse().unwrap()];
    let net = NodeNetwork::open(config, &[]).await.unwrap();
    for n in 0..5 {
        start(node, &net, &pod(&format!("p{n}"))).await;
    }
    let ns = node.namespace("late");
    let error = net.attach(&pod("late"), &ns).await.unwrap_err();
    assert!(error.to_string().contains("10.77.0.0/29: all 5"), "{error}");
    net.detach("p0").await.unwrap();
    net.attach(&pod("late"), &ns).await.unwrap();
}

async fn what_others_have_stays_as_it_is(node: &Node) {
    run("ip", &["link", "add", "docker0", "type", "bridge"]);
    run("ip", &["addr", "add", "172.17.0.1/16", "dev", "docker0"]);
    run("ip", &["link", "set", "docker0", "up"]);
    node::wait_for_addresses();
    node::nft(
        "table ip nat {\n chain POSTROUTING {\n type nat hook postrouting priority 100; policy accept;\n ip saddr 172.17.0.0/16 oifname != \"docker0\" masquerade\n }\n}\n\
         table inet firewall {\n chain input {\n type filter hook input priority 0; policy accept;\n tcp dport 23 drop\n }\n}\n",
    );
    let theirs = || {
        [
            run("ip", &["-o", "addr", "show", "dev", "docker0"]),
            run("ip", &["-o", "addr", "show", "dev", "eth0"]),
            run("nft", &["list", "table", "ip", "nat"]),
            run("nft", &["list", "table", "inet", "firewall"]),
            run("ip", &["route", "show", "dev", "docker0"]),
            run("ip", &["route", "show", "dev", "eth0"]),
            run("ip", &["rule"]),
        ]
    };
    let (theirs_before, before) = (theirs(), node.snapshot());
    let net = node.open(&[]).await;
    start(node, &net, &pod_with_port("a", 8080, 80, PortProtocol::Tcp)).await;
    assert_eq!(theirs(), theirs_before);
    net.detach("a").await.unwrap();
    node.drop_namespace("a");
    net.remove().await.unwrap();
    assert_eq!(theirs(), theirs_before);
    node.assert_as(&before, "");
}

/// The `ip` of some distributions does not write JSON that can be read about
/// interfaces like this one, which other programs may have.
async fn a_tunnel_of_somebody_else_is_no_trouble(node: &Node) {
    let tunnel = [
        "link", "add", "name", "theirs", "type", "vxlan", "id", "7", "dstport", "4789", "dev",
        "eth0",
    ];
    if let Err(reason) = node::try_run("ip", &tunnel) {
        let reason = reason.lines().next().unwrap_or("").to_string();
        node::leave_out(&format!(
            "a_tunnel_of_somebody_else_is_no_trouble: left out: {reason}"
        ));
        return;
    }
    let net = node.open(&[]).await;
    start(node, &net, &pod("a")).await;
    drop(net);
    node.open(&["a"]).await.repair().await.unwrap();
}

async fn a_firewall_that_drops_forwarded_packets_is_named(node: &Node) {
    let net = node.open(&[]).await;
    assert_eq!(net.warnings().await, Vec::<String>::new());
    drop(net);
    node::nft("table ip filter {\n chain FORWARD {\n type filter hook forward priority 0; policy drop;\n }\n}\n");
    let net = node.open(&[]).await;
    let warnings = net.warnings().await;
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("ip filter FORWARD"), "{warnings:?}");

    // Without a rule it does what it says; with those of docs/pod-network.md
    // everything works, also when bridged frames have to pass it.
    let filtered = Path::new("/proc/sys/net/bridge/bridge-nf-call-iptables");
    if filtered.exists() {
        std::fs::write(filtered, "1").unwrap();
    }
    let (web, web_ips) = start(
        node,
        &net,
        &pod_with_port("web", 8080, 80, PortProtocol::Tcp),
    )
    .await;
    let (other, _) = start(node, &net, &pod("other")).await;
    let _web = node::serve(&web, Family::V4, 80);
    let _outside = node::serve(node.outside(), Family::V4, 80);
    let from_outside = || ask(node.outside(), node.address(Family::V4), 8080);
    let to_outside = || ask(&other, node.outside_address(Family::V4), 80);
    assert!(from_outside().is_err());
    assert!(to_outside().is_err());
    assert!(ask(&other, web_ips[0], 80).is_err());
    node::nft(
        "insert rule ip filter FORWARD iifname cave0 accept\n\
         insert rule ip filter FORWARD oifname cave0 ct state established,related accept\n\
         insert rule ip filter FORWARD oifname cave0 ct status dnat accept\n",
    );
    from_outside().unwrap();
    to_outside().unwrap();
    ask(&other, web_ips[0], 80).unwrap();
}

async fn a_range_that_the_node_already_uses_is_refused(node: &Node) {
    let before = node.snapshot();
    for range in ["192.0.2.0/24", "192.0.2.128/25", "192.0.0.0/16"] {
        let mut config = node::config(&node.data_dir());
        config.pod_cidrs = vec![range.parse().unwrap()];
        let error = NodeNetwork::open(config, &[]).await.unwrap_err();
        assert!(
            matches!(error, NetworkError::RangeOverlaps { .. }),
            "{range}: {error}"
        );
        assert!(error.to_string().contains("eth0"), "{error}");
    }
    node.assert_as(&before, "");
}

async fn a_bridge_of_somebody_else_is_not_taken(node: &Node) {
    run("ip", &["link", "add", "cave0", "type", "bridge"]);
    run(
        "ip",
        &["link", "add", "theirs", "master", "cave0", "type", "veth"],
    );
    let before = node.snapshot();
    let error = NodeNetwork::open(node::config(&node.data_dir()), &[])
        .await
        .unwrap_err();
    assert!(
        matches!(error, NetworkError::ForeignInterface { .. }),
        "{error}"
    );
    node.assert_as(&before, "");
}

async fn the_range_can_change_when_no_pod_is_left(node: &Node) {
    let net = node.open(&[]).await;
    let (_, old) = start(node, &net, &pod("a")).await;
    drop(net);
    let mut config = node::config(&node.data_dir());
    config.pod_cidrs = vec!["10.78.0.0/24".parse().unwrap()];
    let error = NodeNetwork::open(config.clone(), &["a".into()])
        .await
        .unwrap_err();
    assert!(error.to_string().contains("default/a"), "{error}");
    let net = NodeNetwork::open(config, &[]).await.unwrap();
    let (_, new) = start(node, &net, &pod("b")).await;
    assert_ne!(old, new);
    assert_eq!(new, ["10.78.0.2".parse::<IpAddr>().unwrap()]);
    let addresses = run("ip", &["-o", "-4", "addr", "show", "dev", "cave0"]);
    assert!(
        addresses.contains("10.78.0.1/24") && !addresses.contains("10.77."),
        "{addresses}"
    );
}

async fn the_mtu_is_that_of_the_way_out(node: &Node) {
    run("ip", &["link", "set", "eth0", "mtu", "1380"]);
    let net = node.open(&[]).await;
    start(node, &net, &pod("a")).await;
    for link in [
        run("ip", &["-o", "link", "show", "dev", "cave0"]),
        run("ip", &["-n", "a", "-o", "link", "show", "dev", "eth0"]),
    ] {
        assert!(link.contains("mtu 1380"), "{link}");
    }
}

async fn a_hundred_pods_come_and_go_at_the_same_time(node: &Node) {
    const PODS: usize = 100;
    let before = node.snapshot();
    let net = node.open(&[]).await;
    let names: Vec<String> = (0..PODS).map(|n| format!("p{n}")).collect();
    for name in &names {
        node.namespace(name);
    }
    let started = Instant::now();
    let mut tasks = tokio::task::JoinSet::new();
    for (n, name) in names.iter().cloned().enumerate() {
        let net = net.clone();
        tasks.spawn(async move {
            let ns = Path::new("/run/netns").join(&name);
            let pod = pod_with_port(&name, 20_000 + n as u16, 80, PortProtocol::Tcp);
            // Some go again before the others have come.
            if n % 4 == 0 {
                net.attach(&pod, &ns).await.unwrap();
                net.detach(&name).await.unwrap();
            }
            net.attach(&pod, &ns).await.unwrap()
        });
    }
    let attached = tasks.join_all().await;
    node::say(&format!(
        "{PODS} pods were attached in {:?}",
        started.elapsed()
    ));
    let addresses: BTreeSet<IpAddr> = attached.iter().flat_map(|a| a.pod_ips()).collect();
    assert_eq!(
        addresses.len(),
        attached.iter().map(|a| a.addresses.len()).sum::<usize>()
    );
    assert_eq!(net.list().await.len(), PODS);

    let first = &attached[0];
    let first_ns = first.netns.clone();
    for a in attached.iter().step_by(9).skip(1) {
        let _server = node::serve(&a.netns, Family::V4, 80);
        ask(&first_ns, a.pod_ips()[0], 80).unwrap();
        ask(
            node.outside(),
            node.address(Family::V4),
            a.pod.ports[0].host_port,
        )
        .unwrap();
    }

    let mut tasks = tokio::task::JoinSet::new();
    for name in names.clone() {
        let net = net.clone();
        tasks.spawn(async move { net.detach(&name).await.unwrap() });
    }
    tasks.join_all().await;
    assert!(net.list().await.is_empty());
    for name in &names {
        node.drop_namespace(name);
    }
    net.remove().await.unwrap();
    node.assert_as(&before, "");
}

async fn a_call_that_nobody_waits_for_is_still_finished(node: &Node) {
    let net = node.open(&[]).await;
    let ns = node.namespace("a");
    let _ = tokio::time::timeout(Duration::from_millis(1), net.attach(&pod("a"), &ns)).await;
    let attached = net.attach(&pod("a"), &ns).await.unwrap();
    assert_eq!(attached.state, AttachmentState::Attached);
    assert_eq!(net.list().await, [attached]);
}

async fn the_node_goes_on_listening_to_its_ipv6_router(node: &Node) {
    if !node.has_ipv6() {
        node::leave_out(
            "the_node_goes_on_listening_to_its_ipv6_router: left out: this kernel has no IPv6",
        );
        return;
    }
    let setting = |name: &str| {
        let path = format!("/proc/sys/net/ipv6/conf/{name}");
        std::fs::read_to_string(path).unwrap().trim().to_string()
    };
    std::fs::write("/proc/sys/net/ipv6/conf/eth0/accept_ra", "1").unwrap();
    assert_eq!(setting("all/forwarding"), "0");
    let net = node.open(&[]).await;
    assert_eq!(setting("all/forwarding"), "1");
    // With 1 a node that forwards would lose the route the router gave it.
    assert_eq!(setting("eth0/accept_ra"), "2");
    assert_eq!(setting("cave0/accept_ra"), "0");
    drop(net);
}

async fn the_route_lists_the_pods_that_are_attached(node: &Node) {
    use tower::ServiceExt;
    let net = node.open(&[]).await;
    let (_, ips) = start(node, &net, &pod("a")).await;
    let state = cave_net::new_state();
    state.connect(net);
    let request = axum::http::Request::get("/api/net/pods");
    let request = request.body(axum::body::Body::empty()).unwrap();
    let response = cave_net::router(state).oneshot(request).await.unwrap();
    assert_eq!(response.status(), 200);
    let body = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    let list: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(list[0]["pod"]["name"], "a");
    assert_eq!(list[0]["addresses"][0], format!("{}/24", ips[0]));
    assert_eq!(list[0]["state"], "attached");
}

/// Somebody asks for a pod to be attached, does not wait, and asks for it to
/// be detached: that is the order in which it happens.
async fn calls_for_one_pod_are_done_in_their_order(node: &Node) {
    let net = node.open(&[]).await;
    let pods: Vec<Pod> = (0..8).map(|n| pod(&format!("p{n}"))).collect();
    for pod in &pods {
        node.namespace(&pod.container_id);
    }
    for round in 0..25 {
        let mut tasks = tokio::task::JoinSet::new();
        for pod in pods.clone() {
            let net = net.clone();
            tasks.spawn(async move {
                let ns = Path::new("/run/netns").join(&pod.container_id);
                let short = Duration::from_millis(1);
                let _ = tokio::time::timeout(short, net.attach(&pod, &ns)).await;
                net.detach(&pod.container_id).await.unwrap();
            });
        }
        tasks.join_all().await;
        assert_eq!(ids(&net).await, Vec::<String>::new(), "round {round}");
    }
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(ids(&net).await, Vec::<String>::new());
    net.remove().await.unwrap();
}

async fn a_range_that_moves_the_gateway_is_refused_while_pods_run(node: &Node) {
    let net = node.open(&[]).await;
    for n in 0..3 {
        start(node, &net, &pod(&format!("p{n}"))).await;
    }
    drop(net);
    // Every pod is in this range as well, but its way out is another one.
    let mut config = node::config(&node.data_dir());
    config.pod_cidrs[0] = "10.77.0.0/16".parse().unwrap();
    let kept: Vec<String> = (0..3).map(|n| format!("p{n}")).collect();
    NodeNetwork::open(config.clone(), &kept).await.unwrap();
    let file = node.data_dir().join("pod-network.json");
    let moved = std::fs::read_to_string(&file)
        .unwrap()
        .replace("10.77.0.", "10.77.128.");
    std::fs::write(&file, moved).unwrap();
    config.pod_cidrs[0] = "10.77.0.0/16".parse().unwrap();
    let error = NodeNetwork::open(config, &kept).await.unwrap_err();
    assert!(error.to_string().contains("default/p0"), "{error}");
}

async fn rules_go_also_when_the_bridge_is_gone_already(node: &Node) {
    let before = node.snapshot();
    let net = node.open(&[]).await;
    run("ip", &["link", "del", "cave0"]);
    net.remove().await.unwrap();
    node.assert_as(&before, "");
}

async fn a_kernel_without_ipv6_is_named(node: &Node) {
    if node.has_ipv6() {
        node::say("a_kernel_without_ipv6_is_named: left out: this kernel has IPv6");
        return;
    }
    let mut config = node::config(&node.data_dir());
    config.pod_cidrs = vec!["fd77::/64".parse().unwrap()];
    let error = NodeNetwork::open(config, &[]).await.unwrap_err();
    assert!(error.to_string().contains("no IPv6"), "{error}");
}

node_tests! { once:
    attach_and_detach_can_be_called_twice,
    attach_repairs_what_was_broken,
    repair_brings_back_rules_and_bridge_settings,
    a_pod_keeps_its_address_over_a_restart_of_the_program,
    a_pod_whose_namespace_was_made_anew_keeps_its_address,
    after_a_crash_only_the_running_pods_are_left,
    a_program_killed_at_any_moment_leaves_nothing_behind,
    nothing_is_left_behind,
    a_failed_attach_leaves_nothing_behind,
    a_used_up_range_is_an_error_and_a_freed_address_is_used,
    what_others_have_stays_as_it_is,
    a_tunnel_of_somebody_else_is_no_trouble,
    a_firewall_that_drops_forwarded_packets_is_named,
    a_range_that_the_node_already_uses_is_refused,
    a_bridge_of_somebody_else_is_not_taken,
    the_range_can_change_when_no_pod_is_left,
    the_mtu_is_that_of_the_way_out,
    a_hundred_pods_come_and_go_at_the_same_time,
    a_call_that_nobody_waits_for_is_still_finished,
    the_node_goes_on_listening_to_its_ipv6_router,
    the_route_lists_the_pods_that_are_attached,
    calls_for_one_pod_are_done_in_their_order,
    a_range_that_moves_the_gateway_is_refused_while_pods_run,
    rules_go_also_when_the_bridge_is_gone_already,
    a_kernel_without_ipv6_is_named,
}

#[tokio::test]
async fn without_the_rights_the_error_says_so() {
    if rustix::process::geteuid().is_root() {
        node::say("without_the_rights_the_error_says_so: left out: the tests run as root");
        return;
    }
    if try_run("ip", &["-V"]).is_err() || try_run("nft", &["--version"]).is_err() {
        node::say("without_the_rights_the_error_says_so: left out: ip or nft is not installed");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let config = NodeNetworkConfig::new(dir.path(), vec!["10.77.0.0/24".parse().unwrap()]);
    let error = NodeNetwork::open(config, &[]).await.unwrap_err();
    assert!(error.to_string().contains("CAP_NET_ADMIN"), "{error}");
}
