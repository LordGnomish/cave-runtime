// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Encryption between nodes, with the WireGuard of the kernel. The site is the
//! one of `nodes`: what goes from node to node passes the router, which looks.

use crate::node::{self, ask, node_tests, try_run, Family, Node, Sniffer};
use crate::nodes::{pod, ranges, Agent, Order, Site};
use crate::trouble::stand_in;
use cave_net::pod_network::NodeInfo;
use std::os::unix::fs::PermissionsExt;

/// Whether this machine has what it needs, and a line when not.
fn can_encrypt(test: &str) -> bool {
    let missing = if try_run("wg", &["--version"]).is_err() {
        "the program wg is not installed"
    } else if try_run("ip", &["link", "add", "name", "try", "type", "wireguard"]).is_err() {
        "this kernel has no WireGuard"
    } else {
        node::run("ip", &["link", "del", "dev", "try"]);
        return true;
    };
    node::leave_out(&format!("encryption::{test}: left out: {missing}"));
    false
}

fn infos(site: &Site) -> Vec<NodeInfo> {
    site.nodes.iter().map(Agent::info).collect()
}

/// Near and far nodes alike, and nothing of it can be read on the way.
async fn pods_reach_each_other_and_nobody_reads_it(node: &Node, family: Family) {
    if !can_encrypt("pods_reach_each_other_and_nobody_reads_it") {
        return;
    }
    let router = Sniffer::new(node.own_ns());
    let site = Site::new(node, "encrypted");
    site.all_reach_each_other(family);
    assert_eq!(router.frames_with_port(80), 0);
    let show = match family {
        Family::V4 => "-4 route show",
        Family::V6 => "-6 route show",
    };
    let one = &site.nodes[0];
    for other in [2, 3] {
        let net = ranges(other)[usize::from(family == Family::V6)].to_string();
        let routes = one.ip(show);
        let route = routes.lines().find(|l| l.starts_with(&net)).unwrap();
        assert!(route.contains("dev cave0w"), "{routes}");
    }
    assert!(
        !one.ip("-o link").contains("cave0x"),
        "one tunnel is enough"
    );
    // The nodes themselves reach the pods of others in the same way.
    let _server = node::serve(&site.pods[2].ns, family, 80);
    ask(&one.ns, site.ip(2, family), 80).unwrap();
    assert_eq!(router.frames_with_port(80), 0);
}

async fn a_lot_of_data_fits(node: &Node, family: Family) {
    if !can_encrypt("a_lot_of_data_fits") {
        return;
    }
    let site = Site::new(node, "encrypted");
    site.all_reach_each_other(family);
    let device = site.nodes[0].ip("-o link show dev cave0w");
    assert!(device.contains("mtu 1440"), "{device}");
    for (from, to) in [(0, 1), (2, 0)] {
        let _sink = node::sink(&site.pods[to].ns, family, 82);
        let speed = node::throughput(&site.pods[from].ns, site.ip(to, family), 82);
        node::say(&format!("encrypted, {family:?}: {speed:.2} Gbit/s"));
        assert!(speed > 0.001, "{from} -> {to}: {speed}");
    }
}

/// A node whose key is not known is named. What is for its pods goes nowhere,
/// and least of all in clear.
async fn a_node_without_a_key_is_named_and_gets_nothing_in_clear(node: &Node) {
    if !can_encrypt("a_node_without_a_key_is_named_and_gets_nothing_in_clear") {
        return;
    }
    let mut site = Site::new(node, "encrypted");
    site.all_reach_each_other(Family::V4);
    let whole = infos(&site);
    let mut all = whole.clone();
    for bad in [None, Some("-key"), Some("bm90IGEga2V5")] {
        all[1].public_key = bad.map(String::from);
        let problems = site.nodes[0].know(&all);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("node2"), "{problems:?}");
        assert!(problems[0].contains("key"), "{problems:?}");
        let router = Sniffer::new(node.own_ns());
        assert!(ask(&site.pods[0].ns, site.ip(1, Family::V4), 80).is_err());
        assert!(ask(&site.nodes[0].ns, site.ip(1, Family::V4), 80).is_err());
        assert_eq!(router.frames_with_port(80), 0, "{bad:?}");
        let _server = node::serve(&site.pods[2].ns, Family::V4, 80);
        ask(&site.pods[0].ns, site.ip(2, Family::V4), 80).unwrap();
    }
    assert_eq!(site.nodes[0].know(&whole), Vec::<String>::new());
    site.all_reach_each_other(Family::V4);
}

/// One node has it switched off. Both sides say so, and nothing gets through.
async fn a_node_that_does_not_encrypt_is_not_let_in(node: &Node) {
    if !can_encrypt("a_node_that_does_not_encrypt_is_not_let_in") {
        return;
    }
    let mut site = Site::new(node, "encrypted");
    site.all_reach_each_other(Family::V4);
    site.nodes[1].open("when needed", &["p2"]);
    let all = infos(&site);
    let problems = site.nodes[0].know(&all);
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].contains("node2"), "{problems:?}");
    let problems = site.nodes[1].know(&all);
    assert_eq!(problems.len(), 2, "{problems:?}");
    for (problem, name) in problems.iter().zip(["node1", "node3"]) {
        assert!(problem.contains(name), "{problems:?}");
        assert!(problem.contains("encrypts"), "{problems:?}");
    }
    let _servers = [0, 1].map(|n| node::serve(&site.pods[n].ns, Family::V4, 80));
    let arrives = Sniffer::new(&site.pods[0].ns);
    assert!(ask(&site.pods[1].ns, site.ip(0, Family::V4), 80).is_err());
    assert_eq!(arrives.frames_with_port(80), 0);
    let router = Sniffer::new(node.own_ns());
    assert!(ask(&site.pods[0].ns, site.ip(1, Family::V4), 80).is_err());
    assert_eq!(router.frames_with_port(80), 0);
}

/// Until the others know a new key they do not reach the node, and send
/// nothing in clear meanwhile. The rest of them goes on.
async fn while_a_key_changes_nothing_goes_in_clear(node: &Node) {
    if !can_encrypt("while_a_key_changes_nothing_goes_in_clear") {
        return;
    }
    let mut site = Site::new(node, "encrypted");
    site.all_reach_each_other(Family::V4);
    let one = &mut site.nodes[0];
    std::fs::remove_file(one.data_dir.join("wireguard.key")).unwrap();
    one.open("encrypted", &["p1"]);
    let router = Sniffer::new(node.own_ns());
    let servers = [0, 1, 2].map(|n| node::serve(&site.pods[n].ns, Family::V4, 80));
    assert!(ask(&site.pods[1].ns, site.ip(0, Family::V4), 80).is_err());
    assert!(ask(&site.pods[0].ns, site.ip(2, Family::V4), 80).is_err());
    ask(&site.pods[1].ns, site.ip(2, Family::V4), 80).expect("two others");
    assert_eq!(router.frames_with_port(80), 0);
    drop(servers);
    assert_eq!(site.introduce(), Vec::<String>::new());
    site.all_reach_each_other(Family::V4);
    assert_eq!(router.frames_with_port(80), 0);
}

/// Each node has a key of its own.
async fn a_key_counts_for_one_node(node: &Node) {
    if !can_encrypt("a_key_counts_for_one_node") {
        return;
    }
    let mut site = Site::new(node, "encrypted");
    let mut all = infos(&site);
    all[2].public_key = all[1].public_key.clone();
    let problems = site.nodes[0].know(&all);
    assert_eq!(problems.len(), 1, "{problems:?}");
    for name in ["node2", "node3", "key"] {
        assert!(problems[0].contains(name), "{problems:?}");
    }
    let _server = node::serve(&site.pods[1].ns, Family::V4, 80);
    ask(&site.pods[0].ns, site.ip(1, Family::V4), 80).expect("the first one has it");
    // The cluster has another key for this node than it uses.
    let mut all = infos(&site);
    all[0].public_key = None;
    let problems = site.nodes[0].know(&all);
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].contains("node1"), "{problems:?}");
}

/// What says it is from a pod of another node, and is not from that node.
async fn what_is_not_from_the_node_of_a_pod_does_not_come_in(node: &Node) {
    if !can_encrypt("what_is_not_from_the_node_of_a_pod_does_not_come_in") {
        return;
    }
    let site = Site::new(node, "encrypted");
    site.all_reach_each_other(Family::V4);
    let _server = node::serve(&site.pods[0].ns, Family::V4, 80);
    let arrives = Sniffer::new(&site.pods[0].ns);
    // From the router, without encryption.
    node::run("ip", &["addr", "add", "10.77.2.9/32", "dev", "lo"]);
    let to = "10.77.1.0/24 via 172.16.1.1";
    let to: Vec<&str> = ["route", "add"].into_iter().chain(to.split(' ')).collect();
    node::run("ip", &to);
    let from = Some("10.77.2.9".parse().unwrap());
    assert!(node::ask_from(node.own_ns(), from, site.ip(0, Family::V4), 80).is_err());
    // From node 3 with its own key, for a pod of node 2.
    site.nodes[2].ip("addr add 10.77.2.9/32 dev lo");
    assert!(node::ask_from(&site.nodes[2].ns, from, site.ip(0, Family::V4), 80).is_err());
    assert_eq!(arrives.frames_with_port(80), 0);
}

/// The key stays on its node, readable for nobody else, and the same after a
/// restart.
async fn a_key_stays_where_it_is(node: &Node) {
    if !can_encrypt("a_key_stays_where_it_is") {
        return;
    }
    let mut site = Site::new(node, "encrypted");
    let one = &mut site.nodes[0];
    let file = one.data_dir.join("wireguard.key");
    let key = std::fs::read_to_string(&file).unwrap();
    let mode = std::fs::metadata(&file).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    let public = one.key.clone().unwrap();
    assert_ne!(key.trim(), public);
    for kept in std::fs::read_dir(&one.data_dir).unwrap() {
        let path = kept.unwrap().path();
        if path.is_file() && path != file {
            let text = std::fs::read_to_string(&path).unwrap();
            assert!(!text.contains(key.trim()), "{}", path.display());
        }
    }
    one.open("encrypted", &["p1"]);
    assert_eq!(one.key.as_ref(), Some(&public));
    site.all_reach_each_other(Family::V4);

    // Without the file there is a new one, and the others have to be told.
    std::fs::remove_file(&file).unwrap();
    site.nodes[0].open("encrypted", &["p1"]);
    assert_ne!(site.nodes[0].key.as_ref(), Some(&public));
    assert_eq!(site.introduce(), Vec::<String>::new());
    site.all_reach_each_other(Family::V4);
}

/// A file that is no key is left as it is, and said.
async fn a_file_that_is_no_key_is_named(node: &Node) {
    if !can_encrypt("a_file_that_is_no_key_is_named") {
        return;
    }
    let mut site = Site::new(node, "encrypted");
    let all = infos(&site);
    let one = &mut site.nodes[0];
    let file = one.data_dir.join("wireguard.key");
    std::fs::write(&file, "something else\n").unwrap();
    assert!(one
        .try_tell(&Order::Key)
        .unwrap_err()
        .contains("wireguard.key"));
    let problems = one.know(&all);
    assert!(
        problems.iter().any(|p| p.contains("wireguard.key")),
        "{problems:?}"
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "something else\n");
}

/// `wg` fails: a way that works goes on, one that is not there is not made
/// without encryption.
async fn trouble_with_the_program_opens_nothing(node: &Node) {
    if !can_encrypt("trouble_with_the_program_opens_nothing") {
        return;
    }
    let dir = stand_in(
        node,
        "wg",
        "if [ -e $dir/fail ] && [ \"$1\" = set ]; then echo no >&2; exit 1; fi\nexec $real \"$@\"",
    );
    let mut site = Site::new(node, "encrypted");
    site.all_reach_each_other(Family::V4);
    let whole = infos(&site);
    std::fs::write(dir.join("fail"), "").unwrap();
    // Something has to be done for node 3 only.
    let mut all = whole.clone();
    all[2].public_key = all[0]
        .public_key
        .clone()
        .map(|_| "AQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eHyA=".to_string());
    let problems = site.nodes[0].know(&all);
    assert!(problems.iter().any(|p| p.contains("node3")), "{problems:?}");
    let server = node::serve(&site.pods[1].ns, Family::V4, 80);
    ask(&site.pods[0].ns, site.ip(1, Family::V4), 80).expect("the way of before");

    // From nothing.
    let one = &mut site.nodes[0];
    one.ip("link del dev cave0w");
    let router = Sniffer::new(node.own_ns());
    let problems = one.know(&whole);
    assert!(!problems.is_empty());
    assert!(ask(&site.pods[0].ns, site.ip(1, Family::V4), 80).is_err());
    assert_eq!(router.frames_with_port(80), 0);
    drop(server);
    std::fs::remove_file(dir.join("fail")).unwrap();
    assert_eq!(site.nodes[0].know(&whole), Vec::<String>::new());
    site.all_reach_each_other(Family::V4);
}

/// Also where the kernel or the programs cannot do it: the pods of a node
/// reach each other, and nothing for others leaves it.
async fn without_wireguard_nothing_leaves_in_clear(node: &Node) {
    let dir = stand_in(
        node,
        "ip",
        "[ \"$1\" = -batch ] || exec $real \"$@\"\n\
         told=$(cat)\n\
         case $told in *\"type wireguard\"*) echo no >&2; exit 1;; esac\n\
         echo \"$told\" | exec $real \"$@\"",
    );
    let mut site = Site::new(node, "when needed");
    site.all_reach_each_other(Family::V4);
    let one = &mut site.nodes[0];
    one.open("encrypted", &["p1"]);
    let beside = one.attach(node, &pod("beside"));
    let all = infos(&site);
    let problems = site.nodes[0].know(&all);
    for name in ["node2", "node3"] {
        assert!(problems.iter().any(|p| p.contains(name)), "{problems:?}");
    }
    let router = Sniffer::new(node.own_ns());
    for other in [1, 2] {
        let _server = node::serve(&site.pods[other].ns, Family::V4, 80);
        let to = site.ip(other, Family::V4);
        assert!(ask(&site.pods[0].ns, to, 80).is_err());
        assert!(ask(&site.nodes[0].ns, to, 80).is_err());
    }
    assert_eq!(router.frames_with_port(80), 0);
    let _server = node::serve(&beside.ns, Family::V4, 80);
    ask(&site.pods[0].ns, crate::of(Family::V4, &beside.ips), 80).unwrap();
    drop(dir);
}

/// Switched on and off again on every node, and taken away.
async fn encryption_comes_and_goes(node: &Node) {
    if !can_encrypt("encryption_comes_and_goes") {
        return;
    }
    let mut site = Site::new(node, "when needed");
    site.all_reach_each_other(Family::V4);
    for (mode, there, gone) in [
        ("encrypted", "cave0w", "cave0x"),
        ("when needed", "cave0x", "cave0w"),
        ("encrypted", "cave0w", "cave0x"),
    ] {
        for n in 0..3 {
            let id = format!("p{}", n + 1);
            site.nodes[n].open(mode, &[&id]);
        }
        assert_eq!(site.introduce(), Vec::<String>::new(), "{mode}");
        site.all_reach_each_other(Family::V4);
        for agent in &site.nodes {
            let links = agent.ip("-o link");
            assert!(links.contains(there) && !links.contains(gone), "{links}");
        }
    }
    let one = &mut site.nodes[0];
    one.tell(&Order::Repair);
    one.tell(&Order::Detach { id: "p1".into() });
    one.tell(&Order::Remove);
    assert!(!one.ip("-o link").contains("cave0"));
    assert!(!one.ip("route show table all").contains("10.77."));
}

/// A node that leaves takes its way along; one that moves is found again.
async fn nodes_come_and_go(node: &Node) {
    if !can_encrypt("nodes_come_and_go") {
        return;
    }
    let mut site = Site::new(node, "encrypted");
    site.all_reach_each_other(Family::V4);
    let all = infos(&site);
    let without = [all[0].clone(), all[2].clone()];
    assert_eq!(site.nodes[0].know(&without), Vec::<String>::new());
    let peers = || {
        node::run(
            "ip",
            &["netns", "exec", "node1", "wg", "show", "cave0w", "peers"],
        )
    };
    assert_eq!(
        peers(),
        format!("{}\n", all[2].public_key.as_ref().unwrap())
    );
    assert_eq!(site.nodes[0].know(&all), Vec::<String>::new());
    assert_eq!(peers().lines().count(), 2);
    let again = site.nodes[1].attach(node, &pod("again"));
    let _server = node::serve(&again.ns, Family::V4, 80);
    ask(&site.pods[0].ns, crate::of(Family::V4, &again.ips), 80).unwrap();
}

node_tests! { both families:
    pods_reach_each_other_and_nobody_reads_it,
    a_lot_of_data_fits,
}

node_tests! { once:
    a_node_without_a_key_is_named_and_gets_nothing_in_clear,
    a_node_that_does_not_encrypt_is_not_let_in,
    while_a_key_changes_nothing_goes_in_clear,
    a_key_counts_for_one_node,
    what_is_not_from_the_node_of_a_pod_does_not_come_in,
    a_key_stays_where_it_is,
    a_file_that_is_no_key_is_named,
    trouble_with_the_program_opens_nothing,
    without_wireguard_nothing_leaves_in_clear,
    encryption_comes_and_goes,
    nodes_come_and_go,
}
