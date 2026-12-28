// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Several nodes: one and two share a network, three is behind a router. Each
//! node is a network namespace in which this program runs once more and does
//! what it is told, line by line.

use crate::node::{self, ask, in_ns, node_tests, run, try_run, Family, Node, Sniffer};
use cave_net::pod_network::{
    ClusterNodes, ClusterState, NodeInfo, NodeNetwork, NodeNetworkConfig, Pod, PodInfo,
    PortMapping, PortProtocol, Tunnel,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::io::{BufRead, BufReader, Write};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::Duration;

const AGENT: &str = "CAVE_NET_TEST_AGENT";

#[derive(Serialize, Deserialize)]
pub(crate) enum Order {
    Open {
        data_dir: PathBuf,
        number: u8,
        tunnel: String,
        running: Vec<String>,
    },
    Attach {
        pod: Pod,
        netns: PathBuf,
    },
    Detach {
        id: String,
    },
    Nodes(ClusterNodes),
    Policies(ClusterState),
    Repair,
    Remove,
    Key,
}

pub(crate) fn ranges(number: u8) -> Vec<ipnet::IpNet> {
    let mut ranges = vec![format!("10.77.{number}.0/24").parse().unwrap()];
    if node::has_ipv6() {
        ranges.push(format!("fd77:0:0:{number}::/64").parse().unwrap());
    }
    ranges
}

/// Not a test of its own: the program on each node.
#[test]
fn the_program_of_a_node() {
    if std::env::var_os(AGENT).is_none() {
        return;
    }
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mut net: Option<NodeNetwork> = None;
    for line in std::io::stdin().lines() {
        let order: Order = serde_json::from_str(&line.unwrap()).unwrap();
        let answer = runtime.block_on(async {
            let done = |()| json!(null);
            match order {
                Order::Open {
                    data_dir,
                    number,
                    tunnel,
                    running,
                } => {
                    drop(net.take());
                    let mut config = NodeNetworkConfig::new(&data_dir, ranges(number));
                    config.cni_conf_dir = data_dir.join("net.d");
                    config.tunnel = match tunnel.as_str() {
                        "always" => Tunnel::Always,
                        "never" => Tunnel::Never,
                        _ => Tunnel::WhenNeeded,
                    };
                    config.encrypt = tunnel == "encrypted";
                    net = Some(NodeNetwork::open(config, &running).await?);
                    Ok(json!(null))
                }
                Order::Attach { pod, netns } => net
                    .as_ref()
                    .unwrap()
                    .attach(&pod, &netns)
                    .await
                    .map(|a| json!(a.pod_ips())),
                Order::Detach { id } => net.as_ref().unwrap().detach(&id).await.map(done),
                Order::Nodes(nodes) => net
                    .as_ref()
                    .unwrap()
                    .apply_nodes(nodes)
                    .await
                    .map(|p| json!(p)),
                Order::Policies(state) => net
                    .as_ref()
                    .unwrap()
                    .apply_policies(state)
                    .await
                    .map(|p| json!(p)),
                Order::Repair => net.as_ref().unwrap().repair().await.map(done),
                Order::Key => net.as_ref().unwrap().public_key().await.map(|k| json!(k)),
                Order::Remove => net.as_ref().unwrap().remove().await.map(done),
            }
        });
        let answer = match answer {
            Ok(value) => json!({"ok": value}),
            Err(e) => json!({"error": cave_net::pod_network::NetworkError::to_string(&e)}),
        };
        writeln!(std::io::stdout(), "\nanswer {answer}").unwrap();
    }
}

pub(crate) struct Agent {
    number: u8,
    pub(crate) ns: PathBuf,
    child: Child,
    orders: ChildStdin,
    answers: BufReader<ChildStdout>,
    pub(crate) data_dir: PathBuf,
    addresses: Vec<IpAddr>,
    pub(crate) key: Option<String>,
}

impl Agent {
    fn start(ns: &Path) -> (Child, ChildStdin, BufReader<ChildStdout>) {
        let mut child = Command::new("nsenter")
            .arg(format!("--net={}", ns.display()))
            .arg(std::env::current_exe().unwrap())
            .args(["--exact", "nodes::the_program_of_a_node", "--nocapture"])
            .env(AGENT, "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let orders = child.stdin.take().unwrap();
        let answers = BufReader::new(child.stdout.take().unwrap());
        (child, orders, answers)
    }

    /// A node with the number `number` in the network `net` of the router.
    fn new(node: &Node, number: u8, net: &str) -> Self {
        let name = format!("node{number}");
        let ns = node.namespace(&name);
        let (v4, v6) = match net {
            "lan" => (
                format!("172.16.1.{number}"),
                format!("2001:db8:1::{number}"),
            ),
            _ => (
                format!("172.16.2.{number}"),
                format!("2001:db8:2::{number}"),
            ),
        };
        run(
            "ip",
            &[
                "link",
                "add",
                "name",
                &format!("to{number}"),
                "master",
                net,
                "type",
                "veth",
                "peer",
                "name",
                "eth0",
                "netns",
                &name,
            ],
        );
        run("ip", &["link", "set", &format!("to{number}"), "up"]);
        run("ip", &["-n", &name, "link", "set", "lo", "up"]);
        run(
            "ip",
            &[
                "-n",
                &name,
                "addr",
                "add",
                &format!("{v4}/24"),
                "dev",
                "eth0",
            ],
        );
        let mut addresses = vec![v4.parse().unwrap()];
        if node::has_ipv6() {
            run(
                "ip",
                &[
                    "-n",
                    &name,
                    "addr",
                    "add",
                    &format!("{v6}/64"),
                    "dev",
                    "eth0",
                    "nodad",
                ],
            );
            addresses.push(v6.parse().unwrap());
        }
        run("ip", &["-n", &name, "link", "set", "eth0", "up"]);
        let third = if net == "lan" { 1 } else { 2 };
        run(
            "ip",
            &[
                "-n",
                &name,
                "route",
                "add",
                "default",
                "via",
                &format!("172.16.{third}.254"),
            ],
        );
        if node::has_ipv6() {
            run(
                "ip",
                &[
                    "-n",
                    &name,
                    "-6",
                    "route",
                    "add",
                    "default",
                    "via",
                    &format!("2001:db8:{third}::fe"),
                ],
            );
        }
        let (child, orders, answers) = Self::start(&ns);
        let data_dir = node.data_dir().join(&name);
        Self {
            number,
            ns,
            child,
            orders,
            answers,
            data_dir,
            addresses,
            key: None,
        }
    }

    pub(crate) fn try_tell(&mut self, order: &Order) -> Result<serde_json::Value, String> {
        writeln!(self.orders, "{}", serde_json::to_string(order).unwrap()).unwrap();
        loop {
            let mut line = String::new();
            assert!(
                self.answers.read_line(&mut line).unwrap() > 0,
                "node {} has ended",
                self.number
            );
            if let Some(answer) = line.strip_prefix("answer ") {
                let answer: serde_json::Value = serde_json::from_str(answer).unwrap();
                return match answer["error"].as_str() {
                    Some(error) => Err(error.into()),
                    None => Ok(answer["ok"].clone()),
                };
            }
        }
    }

    pub(crate) fn tell(&mut self, order: &Order) -> serde_json::Value {
        let number = self.number;
        self.try_tell(order)
            .unwrap_or_else(|e| panic!("node {number}: {e}"))
    }

    pub(crate) fn open(&mut self, tunnel: &str, running: &[&str]) {
        let order = Order::Open {
            data_dir: self.data_dir.clone(),
            number: self.number,
            tunnel: tunnel.into(),
            running: running.iter().map(|s| s.to_string()).collect(),
        };
        self.tell(&order);
        let key = self.try_tell(&Order::Key).ok();
        self.key = key.and_then(|k| serde_json::from_value(k).unwrap());
    }

    pub(crate) fn attach(&mut self, node: &Node, pod: &Pod) -> OnNode {
        let ns = node.namespace(&pod.container_id);
        let ips = self.tell(&Order::Attach {
            pod: pod.clone(),
            netns: ns.clone(),
        });
        OnNode {
            ns,
            ips: serde_json::from_value(ips).unwrap(),
        }
    }

    pub(crate) fn info(&self) -> NodeInfo {
        NodeInfo {
            name: format!("node{}", self.number),
            pod_cidrs: ranges(self.number),
            addresses: self.addresses.clone(),
            public_key: self.key.clone(),
        }
    }

    pub(crate) fn know(&mut self, nodes: &[NodeInfo]) -> Vec<String> {
        let own = format!("node{}", self.number);
        let problems = self.tell(&Order::Nodes(ClusterNodes {
            own,
            nodes: nodes.to_vec(),
        }));
        serde_json::from_value(problems).unwrap()
    }

    pub(crate) fn ip(&self, args: &str) -> String {
        let name = format!("node{}", self.number);
        let args: Vec<&str> = ["-n", &name].into_iter().chain(args.split(' ')).collect();
        run("ip", &args)
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub(crate) struct OnNode {
    pub(crate) ns: PathBuf,
    pub(crate) ips: Vec<IpAddr>,
}

pub(crate) fn pod(id: &str) -> Pod {
    Pod::new(id, "default", id, id)
}

/// The network between the nodes, and the nodes with a pod each.
pub(crate) struct Site {
    pub(crate) nodes: Vec<Agent>,
    pub(crate) pods: Vec<OnNode>,
}

impl Site {
    pub(crate) fn new(node: &Node, tunnel: &str) -> Self {
        for (net, third) in [("lan", 1), ("far", 2)] {
            // A bridge without an address of its own takes that of a port, and a
            // node that moves away would take the address of the router along.
            let hardware = format!("02:00:00:00:00:0{third}");
            run(
                "ip",
                &[
                    "link", "add", "name", net, "address", &hardware, "type", "bridge",
                ],
            );
            run(
                "ip",
                &["addr", "add", &format!("172.16.{third}.254/24"), "dev", net],
            );
            if node::has_ipv6() {
                run(
                    "ip",
                    &[
                        "addr",
                        "add",
                        &format!("2001:db8:{third}::fe/64"),
                        "dev",
                        net,
                        "nodad",
                    ],
                );
            }
            run("ip", &["link", "set", net, "up"]);
        }
        std::fs::write("/proc/sys/net/ipv4/ip_forward", "1").unwrap();
        if node::has_ipv6() {
            std::fs::write("/proc/sys/net/ipv6/conf/all/forwarding", "1").unwrap();
        }
        let mut nodes = vec![
            Agent::new(node, 1, "lan"),
            Agent::new(node, 2, "lan"),
            Agent::new(node, 3, "far"),
        ];
        let mut pods = Vec::new();
        for agent in &mut nodes {
            agent.open(tunnel, &[]);
            pods.push(agent.attach(node, &pod(&format!("p{}", agent.number))));
        }
        let mut site = Self { nodes, pods };
        site.wait_for_addresses();
        let problems = site.introduce();
        assert_eq!(problems.is_empty(), tunnel != "never", "{problems:?}");
        site
    }

    /// While the kernel still looks whether somebody else has the link-local
    /// address of an interface, it does not ask for neighbours there, and
    /// what a node passes on over IPv6 waits.
    fn wait_for_addresses(&self) {
        node::wait_for_addresses();
        for node in &self.nodes {
            node::wait_until("the addresses can be used", || {
                node.ip("addr").matches("tentative").count() == 0
            });
        }
    }

    /// Tells every node of all the others.
    pub(crate) fn introduce(&mut self) -> Vec<String> {
        let all: Vec<NodeInfo> = self.nodes.iter().map(Agent::info).collect();
        self.nodes.iter_mut().flat_map(|n| n.know(&all)).collect()
    }

    pub(crate) fn ip(&self, n: usize, family: Family) -> IpAddr {
        crate::of(family, &self.pods[n].ips)
    }

    /// Every pod reaches every other one, and is seen with its own address.
    pub(crate) fn all_reach_each_other(&self, family: Family) {
        let servers: Vec<_> = self
            .pods
            .iter()
            .map(|p| node::serve(&p.ns, family, 80))
            .collect();
        for from in 0..self.pods.len() {
            for to in (0..self.pods.len()).filter(|to| *to != from) {
                let mut seen = None;
                // The first packet has to find its way through several hands.
                node::wait_until(&format!("{from} reaches {to}"), || {
                    seen = ask(&self.pods[from].ns, self.ip(to, family), 80).ok();
                    seen.is_some()
                });
                assert_eq!(
                    seen.unwrap(),
                    self.ip(from, family).to_string(),
                    "{from} -> {to}"
                );
            }
        }
        drop(servers);
    }
}

async fn pods_of_every_node_reach_each_other(node: &Node, family: Family) {
    let mut site = Site::new(node, "when needed");
    site.all_reach_each_other(family);
    // A route where the nodes share a network, the tunnel where not.
    let one = &site.nodes[0];
    let show = if family == Family::V4 {
        "-4 route show"
    } else {
        "-6 route show"
    };
    let routes = one.ip(show);
    let of = |n: u8| {
        let net = ranges(n)[usize::from(family == Family::V6)].to_string();
        routes
            .lines()
            .find(|l| l.starts_with(&net))
            .unwrap_or_else(|| panic!("{net} in {routes}"))
            .to_string()
    };
    assert!(of(2).contains("dev eth0"), "{routes}");
    assert!(of(3).contains("dev cave0x"), "{routes}");

    // The nodes reach the pods of others, and a mapped port works from there.
    let _server = node::serve(&site.pods[2].ns, family, 80);
    ask(&site.nodes[0].ns, site.ip(2, family), 80).unwrap();
    ask(&site.nodes[1].ns, site.ip(2, family), 80).unwrap();
    let mut web = pod("web");
    web.ports.push(PortMapping {
        host_ip: None,
        host_port: 8080,
        container_port: 80,
        protocol: PortProtocol::Tcp,
    });
    let on_two = site.nodes[1].attach(node, &web);
    let _web = node::serve(&on_two.ns, family, 80);
    ask(
        &site.pods[0].ns,
        crate::of(family, &site.nodes[1].addresses),
        8080,
    )
    .unwrap();
}

async fn everything_can_go_through_the_tunnel(node: &Node, family: Family) {
    let site = Site::new(node, "always");
    let at_lan = Sniffer::new(&site.nodes[1].ns);
    site.all_reach_each_other(family);
    let routes = site.nodes[0].ip("-4 route show");
    assert_eq!(routes.matches("dev cave0x").count(), 2, "{routes}");
    drop(at_lan);
}

async fn a_lot_of_data_fits_through_the_tunnel(node: &Node, family: Family) {
    let site = Site::new(node, "when needed");
    // The way is measured, not how long it takes to find it.
    site.all_reach_each_other(family);
    // What does not fit is told to the pod; it is not cut to pieces outside.
    let device = site.nodes[0].ip("-o link show dev cave0x");
    assert!(device.contains("mtu 1450"), "{device}");
    let _sinks: Vec<_> = site
        .pods
        .iter()
        .map(|p| node::sink(&p.ns, family, 82))
        .collect();
    for (from, to) in [(0, 1), (0, 2), (2, 0)] {
        let speed = node::throughput(&site.pods[from].ns, site.ip(to, family), 82);
        node::say(&format!(
            "node {} to node {}, {family:?}: {speed:.1} Gbit/s",
            from + 1,
            to + 1
        ));
        assert!(speed > 0.01, "{from} -> {to}: {speed}");
    }
    // Datagrams of the size of the wire of a pod, too.
    let _server = node::serve_udp(&site.pods[2].ns, family, 53, "got it");
    let client = in_ns(&site.pods[0].ns, || node::udp_client(family));
    client
        .set_read_timeout(Some(Duration::from_millis(300)))
        .unwrap();
    let mut answer = [0; 10];
    let arrived = (0..10).any(|_| {
        let _ = client.send_to(&[7; 1400], (site.ip(2, family), 53));
        client.recv_from(&mut answer).is_ok()
    });
    assert!(arrived);
}

async fn policies_see_pods_of_other_nodes(node: &Node, family: Family) {
    let mut site = Site::new(node, "when needed");
    let pods: Vec<PodInfo> = site.pods.iter().enumerate().map(|(n, p)| {
        serde_json::from_value(json!({"namespace": "default", "name": format!("p{}", n + 1), "labels": {"n": (n + 1).to_string()}, "ips": p.ips})).unwrap()
    }).collect();
    let policy = json!({"metadata": {"namespace": "default", "name": "p"}, "spec": {
        "podSelector": {"matchLabels": {"n": "1"}},
        "ingress": [{"from": [{"podSelector": {"matchLabels": {"n": "3"}}}]}]}});
    let state = ClusterState {
        namespaces: Vec::new(),
        pods,
        policies: vec![serde_json::from_value(policy).unwrap()],
    };
    for agent in &mut site.nodes {
        agent.tell(&Order::Policies(state.clone()));
    }
    let _server = node::serve(&site.pods[0].ns, family, 80);
    node::wait_until("the third reaches the first", || {
        ask(&site.pods[2].ns, site.ip(0, family), 80).is_ok()
    });
    assert!(ask(&site.pods[1].ns, site.ip(0, family), 80).is_err());
}

async fn only_nodes_can_use_the_tunnel(node: &Node, family: Family) {
    let site = Site::new(node, "when needed");
    let server = node::serve(&site.pods[0].ns, family, 80);
    node::wait_until("the tunnel works", || {
        ask(&site.pods[2].ns, site.ip(0, family), 80).is_ok()
    });
    let sniffer = Sniffer::new(&site.pods[0].ns);
    // Another machine of the network makes a tunnel with the same settings,
    // and one sends plainly with the address of a pod.
    let device: serde_json::Value = {
        let text = site.nodes[0].ip("-d link show dev cave0x");
        let words: Vec<&str> = text.split_whitespace().collect();
        let after =
            |word: &str| words[words.iter().position(|w| *w == word).unwrap() + 1].to_string();
        json!({"id": after("id"), "port": after("dstport"), "mac": after("link/ether")})
    };
    let text = |key: &str| device[key].as_str().unwrap().to_string();
    let stranger = node.namespace("stranger");
    run(
        "ip",
        &[
            "link",
            "add",
            "name",
            "tostranger",
            "master",
            "lan",
            "type",
            "veth",
            "peer",
            "name",
            "eth0",
            "netns",
            "stranger",
        ],
    );
    run("ip", &["link", "set", "tostranger", "up"]);
    let ip = |args: &str| {
        run(
            "ip",
            &["-n", "stranger"]
                .into_iter()
                .chain(args.split(' '))
                .collect::<Vec<_>>(),
        )
    };
    ip("addr add 172.16.1.66/24 dev eth0");
    ip("link set eth0 up");
    ip(&format!(
        "link add name x type vxlan id {} remote 172.16.1.1 dstport {} dev eth0",
        text("id"),
        text("port")
    ));
    let (from, whole, version) = match family {
        Family::V4 => ("10.77.3.9", 32, "-4"),
        Family::V6 => ("fd77:0:0:3::9", 128, "-6"),
    };
    ip(&format!(
        "addr add {from}/{whole} dev x{}",
        if family == Family::V6 { " nodad" } else { "" }
    ));
    ip("link set x up");
    let target = site.ip(0, family);
    ip(&format!("{version} route add {target} dev x"));
    ip(&format!(
        "neigh add {target} lladdr {} dev x nud permanent",
        text("mac")
    ));
    sniffer.frames_with_port(80);
    assert!(ask(&stranger, target, 80).is_err());
    assert_eq!(sniffer.frames_with_port(80), 0, "nothing of it arrives");

    ip(&format!("{version} route del {target} dev x"));
    let near = crate::of(family, &site.nodes[0].addresses);
    if family == Family::V6 {
        ip("addr add 2001:db8:1::66/64 dev eth0 nodad");
    }
    let own_range = if family == Family::V4 {
        "10.77.1.9"
    } else {
        "fd77:0:0:1::9"
    };
    ip(&format!("{version} route add {target} via {near} dev eth0"));
    ip(&format!(
        "addr add {own_range}/{whole} dev eth0{}",
        if family == Family::V6 { " nodad" } else { "" }
    ));
    assert!(node::ask_from(&stranger, Some(own_range.parse().unwrap()), target, 80).is_err());
    assert_eq!(sniffer.frames_with_port(80), 0, "nothing of it arrives");
    drop(server);
}

node_tests! { both families:
    pods_of_every_node_reach_each_other,
    everything_can_go_through_the_tunnel,
    a_lot_of_data_fits_through_the_tunnel,
    policies_see_pods_of_other_nodes,
    only_nodes_can_use_the_tunnel,
}

async fn nodes_come_and_go(node: &Node) {
    let mut site = Site::new(node, "when needed");
    site.all_reach_each_other(Family::V4);
    let all: Vec<NodeInfo> = site.nodes.iter().map(Agent::info).collect();
    // The third leaves the cluster, and comes back with another address.
    site.nodes[0].know(&all[..2]);
    let routes = site.nodes[0].ip("route show");
    assert!(!routes.contains("10.77.3.0/24"), "{routes}");
    // Nobody else is behind the router, so there is no tunnel any more.
    assert!(!site.nodes[0].ip("-o link").contains("cave0x"));
    site.nodes[2].ip("addr del 172.16.2.3/24 dev eth0");
    site.nodes[2].ip("addr add 172.16.2.33/24 dev eth0");
    site.nodes[2].ip("route replace default via 172.16.2.254");
    site.nodes[2].addresses[0] = "172.16.2.33".parse().unwrap();
    assert_eq!(site.introduce(), Vec::<String>::new());
    site.all_reach_each_other(Family::V4);
    // The second moves behind the router: the route becomes the tunnel.
    run("ip", &["link", "set", "to2", "master", "far"]);
    for change in [
        "addr add 172.16.2.2/24 dev eth0",
        "addr del 172.16.1.2/24 dev eth0",
        "route replace default via 172.16.2.254",
    ] {
        site.nodes[1].ip(change);
    }
    site.nodes[1].addresses = vec!["172.16.2.2".parse().unwrap()];
    assert_eq!(site.introduce(), Vec::<String>::new());
    site.all_reach_each_other(Family::V4);
}

async fn the_way_to_other_nodes_survives_a_restart_and_a_repair(node: &Node) {
    let mut site = Site::new(node, "when needed");
    let (child, orders, answers) = Agent::start(&site.nodes[0].ns);
    let mut old = std::mem::replace(&mut site.nodes[0].child, child);
    site.nodes[0].orders = orders;
    site.nodes[0].answers = answers;
    old.kill().unwrap();
    old.wait().unwrap();
    site.all_reach_each_other(Family::V4);
    // Nobody has told it of the nodes again, and still no address is changed.
    site.nodes[0].open("when needed", &["p1"]);
    site.all_reach_each_other(Family::V4);
    site.nodes[0].ip("link del cave0x");
    site.nodes[0].ip("route del 10.77.2.0/24");
    site.nodes[0].tell(&Order::Repair);
    site.all_reach_each_other(Family::V4);
}

async fn a_node_that_cannot_be_used_is_named_and_the_others_work(node: &Node) {
    let mut site = Site::new(node, "never");
    // The third is behind a router, and there is to be no tunnel.
    let all: Vec<NodeInfo> = site.nodes.iter().map(Agent::info).collect();
    let problems = site.nodes[0].know(&all);
    assert!(!problems.is_empty());
    assert!(problems.iter().all(|p| p.contains("node3")), "{problems:?}");
    // One says it has the range of this node, one has a range that another
    // program already leads somewhere.
    site.nodes[0].ip("route add 10.77.9.0/24 via 172.16.1.254");
    let more = |name: &str, range: &str| NodeInfo {
        name: name.into(),
        pod_cidrs: vec![range.parse().unwrap()],
        addresses: vec!["172.16.1.99".parse().unwrap()],
        public_key: None,
    };
    let nodes = [
        all[0].clone(),
        all[1].clone(),
        more("same", "10.77.1.0/25"),
        more("twice", "10.77.2.0/24"),
        more("led", "10.77.9.0/24"),
        more("piece", "172.16.1.128/25"),
        more("around", "172.16.0.0/16"),
    ];
    let problems = site.nodes[0].know(&nodes);
    for (problem, name) in problems
        .iter()
        .zip(["same", "twice", "led", "piece", "around"])
    {
        assert!(problem.contains(name), "{problems:?}");
    }
    assert_eq!(problems.len(), 5, "{problems:?}");
    assert!(site.nodes[0]
        .ip("route show 10.77.9.0/24")
        .contains("172.16.1.254"));
    let _server = node::serve(&site.pods[1].ns, Family::V4, 80);
    ask(&site.pods[0].ns, site.ip(1, Family::V4), 80).unwrap();
}

/// Somebody else has an interface with the name of the tunnel.
async fn without_a_tunnel_the_near_nodes_are_reached(node: &Node) {
    let mut site = Site::new(node, "never");
    let one = &mut site.nodes[0];
    one.ip("link add name cave0x type bridge");
    one.ip("link set dev cave0x alias mine");
    one.open("when needed", &["p1"]);
    let all: Vec<NodeInfo> = site.nodes.iter().map(Agent::info).collect();
    let problems = site.nodes[0].know(&all);
    let is_far = |p: &String| p.contains("node3") && p.contains("cave0x");
    assert_eq!(problems.len(), ranges(3).len(), "{problems:?}");
    assert!(problems.iter().all(is_far), "{problems:?}");
    let _server = node::serve(&site.pods[1].ns, Family::V4, 80);
    ask(&site.pods[0].ns, site.ip(1, Family::V4), 80).unwrap();
}

/// The tunnel is there and works, and once `ip` fails for it.
async fn a_tunnel_that_works_is_not_given_up(node: &Node) {
    let dir = crate::trouble::stand_in(
        node,
        "ip",
        "[ \"$1\" = -batch ] || exec $real \"$@\"\n\
         told=$(cat)\n\
         case $told in *\"dev cave0x address\"*) [ ! -e $dir/fail ] || exit 1;; esac\n\
         echo \"$told\" | exec $real \"$@\"",
    );
    let mut site = Site::new(node, "when needed");
    site.all_reach_each_other(Family::V4);
    let all: Vec<NodeInfo> = site.nodes.iter().map(Agent::info).collect();
    std::fs::write(dir.join("fail"), "").unwrap();
    let problems = site.nodes[0].know(&all);
    assert_eq!(problems.len(), ranges(3).len(), "{problems:?}");
    let _server = node::serve(&site.pods[2].ns, Family::V4, 80);
    ask(&site.pods[0].ns, site.ip(2, Family::V4), 80).expect("the way of before");
    std::fs::remove_file(dir.join("fail")).unwrap();
    assert_eq!(site.nodes[0].know(&all), Vec::<String>::new());
}

/// The far node begins again with the range of a node that is gone.
async fn a_node_gets_another_range(node: &Node) {
    let mut site = Site::new(node, "when needed");
    site.all_reach_each_other(Family::V4);
    let far = &mut site.nodes[2];
    far.tell(&Order::Detach { id: "p3".into() });
    far.tell(&Order::Open {
        data_dir: far.data_dir.clone(),
        number: 9,
        tunnel: "when needed".into(),
        running: Vec::new(),
    });
    site.pods[2] = site.nodes[2].attach(node, &pod("again"));
    let mut all: Vec<NodeInfo> = site.nodes.iter().map(Agent::info).collect();
    all[2].pod_cidrs = ranges(9);
    for agent in &mut site.nodes {
        assert_eq!(agent.know(&all), Vec::<String>::new());
    }
    site.all_reach_each_other(Family::V4);
}

/// Through the tunnel comes what pods of known nodes send, nothing else.
async fn other_addresses_do_not_come_through_the_tunnel(node: &Node) {
    let site = Site::new(node, "always");
    site.all_reach_each_other(Family::V4);
    let _server = node::serve(&site.pods[0].ns, Family::V4, 80);
    site.nodes[2].ip("addr add 198.51.100.7/32 dev lo");
    let sniffer = Sniffer::new(&site.pods[0].ns);
    let from = Some("198.51.100.7".parse().unwrap());
    assert!(node::ask_from(&site.nodes[2].ns, from, site.ip(0, Family::V4), 80).is_err());
    assert_eq!(sniffer.frames_with_port(80), 0, "nothing of it arrives");
}

async fn nothing_is_left_of_the_way_to_other_nodes(node: &Node) {
    let mut site = Site::new(node, "when needed");
    site.all_reach_each_other(Family::V4);
    let agent = &mut site.nodes[0];
    agent.tell(&Order::Detach { id: "p1".into() });
    agent.tell(&Order::Remove);
    let links = agent.ip("-o link");
    assert!(!links.contains("cave0"), "{links}");
    let routes = agent.ip("route show table all");
    assert!(!routes.contains("10.77."), "{routes}");
    let rules = try_run("ip", &["netns", "exec", "node1", "nft", "list", "ruleset"]).unwrap();
    assert_eq!(rules, "");
}

/// The port of the tunnel is for the nodes: a pod reaches it at the address of
/// a pod, and nowhere else. On nodes that need no tunnel it is the same.
async fn what_pods_send_to_the_port_of_the_tunnel(node: &Node, family: Family) {
    let mut site = Site::new(node, "never");
    let (from, to) = (&site.pods[0].ns, &site.nodes[1].ns);
    let address = crate::of(family, &site.nodes[1].addresses);
    let _servers = [
        node::serve_udp(to, family, 8474, "node"),
        node::serve_udp(to, family, 8475, "node"),
        node::serve_udp(&site.pods[1].ns, family, 8474, "pod"),
    ];
    let client = in_ns(from, || node::udp_client(family));
    assert_eq!(node::ask_udp(&client, address, 8475).unwrap(), "node");
    let beside = site.nodes[0].attach(node, &pod("beside"));
    let _beside = node::serve_udp(&beside.ns, family, 8474, "beside");
    let (near, far) = (crate::of(family, &beside.ips), site.ip(1, family));
    assert_eq!(node::ask_udp(&client, near, 8474).unwrap(), "beside");
    assert_eq!(node::ask_udp(&client, far, 8474).unwrap(), "pod");
    assert!(node::ask_udp(&client, address, 8474).is_err());

    // Behind the address of a service, too.
    let (keyword, service) = match family {
        Family::V4 => ("ip", "192.0.2.10"),
        Family::V6 => ("ip6", "2001:db8:99::10"),
    };
    let to = std::net::SocketAddr::new(address, 0).to_string();
    let to = to.strip_suffix(":0").unwrap();
    let rules = format!(
        "table inet service {{ chain prerouting {{ type nat hook prerouting priority -110; \
         {keyword} daddr {service} udp dport 53 dnat {keyword} to {to}:8474; \
         {keyword} daddr {service} udp dport 54 dnat {keyword} to {to}:8475; }}; }}"
    );
    run("ip", &["netns", "exec", "node1", "nft", &rules]);
    let service = service.parse().unwrap();
    assert_eq!(node::ask_udp(&client, service, 54).unwrap(), "node");
    assert!(node::ask_udp(&client, service, 53).is_err());

    // The nodes themselves use it.
    let client = in_ns(&site.nodes[0].ns, || node::udp_client(family));
    assert_eq!(node::ask_udp(&client, address, 8474).unwrap(), "node");
}

/// A port of a node that `rules` lead elsewhere, as those of a service do.
fn lead(on: &str, rules: &str) {
    let table = format!(
        "table inet service {{ chain prerouting {{ type nat hook prerouting priority -110; {rules} }}; \
         chain postrouting {{ type nat hook postrouting priority 90; udp dport {{ 8474, 8475 }} masquerade; }}; }}"
    );
    run("ip", &["netns", "exec", on, "nft", &table]);
}

/// The same for what a service leads there: to the node of the pod itself,
/// and by way of a port of another node.
async fn services_do_not_lead_to_the_port_of_the_tunnel(node: &Node, family: Family) {
    let site = Site::new(node, "never");
    let (keyword, service) = match family {
        Family::V4 => ("ip", "192.0.2.10"),
        Family::V6 => ("ip6", "2001:db8:99::10"),
    };
    let own = crate::of(family, &site.nodes[0].addresses);
    let to = match own {
        IpAddr::V4(ip) => ip.to_string(),
        IpAddr::V6(ip) => format!("[{ip}]"),
    };
    let _servers = [
        node::serve_udp(&site.nodes[0].ns, family, 8474, "node"),
        node::serve_udp(&site.nodes[0].ns, family, 8475, "node"),
    ];
    lead(
        "node1",
        &format!(
            "{keyword} daddr {service} udp dport 53 dnat {keyword} to {to}:8474; \
             {keyword} daddr {service} udp dport 54 dnat {keyword} to {to}:8475;"
        ),
    );
    lead(
        "node2",
        &format!(
            "udp dport 30053 dnat {keyword} to {to}:8474; udp dport 30054 dnat {keyword} to {to}:8475;"
        ),
    );
    let client = in_ns(&site.pods[0].ns, || node::udp_client(family));
    let service = service.parse().unwrap();
    let other = crate::of(family, &site.nodes[1].addresses);
    assert_eq!(node::ask_udp(&client, service, 54).unwrap(), "node");
    assert_eq!(node::ask_udp(&client, other, 30054).unwrap(), "node");
    assert!(node::ask_udp(&client, service, 53).is_err());
    assert!(node::ask_udp(&client, other, 30053).is_err());
}

/// A client may have any port of its own, also this one; a node has another.
async fn a_client_whose_port_is_that_of_the_tunnel(node: &Node, family: Family) {
    let mut site = Site::new(node, "never");
    let mut dns = pod("dns");
    dns.ports.push(PortMapping {
        host_ip: None,
        host_port: 5353,
        container_port: 53,
        protocol: PortProtocol::Udp,
    });
    let dns = site.nodes[0].attach(node, &dns);
    let _server = node::serve_udp(&dns.ns, family, 53, "dns");
    let address = crate::of(family, &site.nodes[0].addresses);
    let any = match family {
        Family::V4 => "0.0.0.0",
        Family::V6 => "::",
    };
    let bound = |port: u16| std::net::UdpSocket::bind((any, port)).unwrap();
    for port in [8473, 8474] {
        let client = in_ns(node.own_ns(), || bound(port));
        let answer = node::ask_udp(&client, address, 5353);
        assert_eq!(answer.expect("an answer"), "dns", "from {port}");
    }
    let client = in_ns(&site.nodes[1].ns, || bound(8474));
    assert!(node::ask_udp(&client, address, 5353).is_err());
}

/// The address of a pod on another node goes to another pod: what the first
/// one was allowed ends on this node, too.
async fn flows_end_when_an_address_has_another_pod(node: &Node, family: Family) {
    let mut site = Site::new(node, "never");
    let state = |name: &str| -> ClusterState {
        serde_json::from_value(json!({
            "namespaces": [],
            "pods": [
                {"namespace": "default", "name": name, "labels": {"name": name}, "ips": site.pods[0].ips},
                {"namespace": "default", "name": "p2", "labels": {"name": "p2"}, "ips": site.pods[1].ips},
            ],
            "policies": [{"metadata": {"namespace": "default", "name": "p"}, "spec": {
                "podSelector": {"matchLabels": {"name": "p2"}},
                "ingress": [{"from": [{"podSelector": {"matchLabels": {"name": "p1"}}}]}]}}],
        }))
        .unwrap()
    };
    let (first, second) = (state("p1"), state("next"));
    let _server = node::serve_udp(&site.pods[1].ns, family, 53, "yes");
    let client = in_ns(&site.pods[0].ns, || node::udp_client(family));
    let address = site.ip(1, family);
    site.nodes[1].tell(&Order::Policies(first.clone()));
    assert_eq!(node::ask_udp(&client, address, 53).unwrap(), "yes");
    // Nothing new, so it goes on.
    site.nodes[1].tell(&Order::Policies(first));
    assert_eq!(node::ask_udp(&client, address, 53).unwrap(), "yes");
    site.nodes[1].tell(&Order::Policies(second));
    assert!(node::ask_udp(&client, address, 53).is_err());
}

node_tests! { both families:
    what_pods_send_to_the_port_of_the_tunnel,
    services_do_not_lead_to_the_port_of_the_tunnel,
    a_client_whose_port_is_that_of_the_tunnel,
    flows_end_when_an_address_has_another_pod,
}

node_tests! { once:
    nodes_come_and_go,
    the_way_to_other_nodes_survives_a_restart_and_a_repair,
    a_node_that_cannot_be_used_is_named_and_the_others_work,
    without_a_tunnel_the_near_nodes_are_reached,
    a_tunnel_that_works_is_not_given_up,
    a_node_gets_another_range,
    other_addresses_do_not_come_through_the_tunnel,
    nothing_is_left_of_the_way_to_other_nodes,
}
