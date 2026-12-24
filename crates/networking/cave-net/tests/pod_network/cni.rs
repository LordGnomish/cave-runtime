// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The CNI plugins of an operator, with small plugins that write down how they
//! are called, and with the real ones where they are installed. The protocol
//! is that of containernetworking/cni SPEC.md 1.1.0 (tag v1.3.0).

use crate::node::{self, ask, node_tests, run, Family, Node};
use crate::{ids, pod, pod_with_port, start};
use cave_net::pod_network::{NodeNetwork, NodeNetworkConfig, PortProtocol, Provider};
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

/// Makes an interface when it is called `first`, passes on what it got when
/// it is called `second`, and fails when a file tells it to.
const PLUGIN: &str = r#"#!/bin/sh
dir=${0%/*}; me=${0##*/}
n=$(ls "$dir/calls" | wc -l)
call=$(printf '%s/calls/%02d %s %s' "$dir" "$n" "$me" "$CNI_COMMAND")
cat > "$call.tmp"
{ env | grep ^CNI_ | sort; } > "$dir/env.$me.$CNI_COMMAND"
mv "$call.tmp" "$call"
if [ -e "$dir/fail.$me.$CNI_COMMAND" ]; then
    echo '{"cniVersion":"1.0.0","code":11,"msg":"no luck","details":"try later"}'
    exit 1
fi
[ "$me" = first ] || extra=',"dns":{"nameservers":["192.0.2.53"]}'
case $CNI_COMMAND in
ADD)
    if [ "$me" = first ]; then
        ip link add name first0 type veth peer name "$CNI_IFNAME" netns "$CNI_NETNS" || exit 1
    fi
    cat <<END
{"cniVersion":"1.0.0",
 "interfaces":[{"name":"first0"},{"name":"$CNI_IFNAME","sandbox":"$CNI_NETNS"}],
 "ips":[{"interface":1,"address":"198.51.100.7/24","gateway":"198.51.100.1"},
        {"interface":0,"address":"198.51.100.1/24"},
        {"interface":1,"address":"2001:db8:1::7/64"}]$extra}
END
    ;;
DEL) [ "$me" != first ] || ip link del first0 2>/dev/null || true ;;
esac
"#;

struct Plugins {
    bin: PathBuf,
    conf: PathBuf,
}

impl Plugins {
    fn install(node: &Node, names: &[&str]) -> Self {
        let plugins = Self {
            bin: node.data_dir().join("bin"),
            conf: node.data_dir().join("net.d"),
        };
        std::fs::create_dir_all(plugins.bin.join("calls")).unwrap();
        std::fs::create_dir_all(&plugins.conf).unwrap();
        for name in names {
            let path = plugins.bin.join(name);
            std::fs::write(&path, PLUGIN).unwrap();
            std::fs::set_permissions(&path, PermissionsExt::from_mode(0o755)).unwrap();
        }
        plugins
    }

    fn configure(&self, file: &str, config: &Value) {
        std::fs::write(self.conf.join(file), config.to_string()).unwrap();
    }

    /// The names of the calls so far, `first ADD`, and what each was given.
    fn calls(&self) -> Vec<(String, Value)> {
        let dir = self.bin.join("calls");
        let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
            .unwrap()
            .map(|f| f.unwrap().path())
            .collect();
        files.sort();
        files
            .iter()
            .map(|file| {
                let name = file.file_name().unwrap().to_str().unwrap();
                let input = std::fs::read_to_string(file).unwrap();
                (name[3..].to_string(), serde_json::from_str(&input).unwrap())
            })
            .collect()
    }

    fn call_names(&self) -> Vec<String> {
        self.calls().into_iter().map(|(name, _)| name).collect()
    }

    fn env(&self, call: &str) -> String {
        std::fs::read_to_string(self.bin.join(format!("env.{call}"))).unwrap()
    }

    fn fail(&self, call: &str, yes: bool) {
        let path = self.bin.join(format!("fail.{call}"));
        if yes {
            std::fs::write(path, "").unwrap();
        } else {
            std::fs::remove_file(path).unwrap();
        }
    }
}

fn two_plugins() -> Value {
    json!({
        "cniVersion": "1.0.0",
        "name": "operators-net",
        "plugins": [
            {"type": "first", "own": {"setting": 1}, "capabilities": {"bandwidth": true}},
            {"type": "second", "capabilities": {"portMappings": true}},
        ],
    })
}

async fn the_plugins_of_the_operator_are_used(node: &Node) {
    let plugins = Plugins::install(node, &["first", "second"]);
    plugins.configure("10-operator.conflist", &two_plugins());
    let before = node.snapshot();
    let net = node.open(&[]).await;
    assert_eq!(node.snapshot(), before, "no bridge and no rules of ours");

    let web = pod_with_port("web", 8080, 80, PortProtocol::Tcp);
    let ns = node.namespace("web");
    let attachment = net.attach(&web, &ns).await.unwrap();
    assert_eq!(attachment.provider, Provider::Cni("operators-net".into()));
    // Only the addresses of the interface in the pod.
    let addresses: Vec<String> = attachment.addresses.iter().map(|a| a.to_string()).collect();
    assert_eq!(addresses, ["198.51.100.7/24", "2001:db8:1::7/64"]);
    assert_eq!(
        attachment.gateways,
        ["198.51.100.1".parse::<std::net::IpAddr>().unwrap()]
    );

    let calls = plugins.calls();
    assert_eq!(plugins.call_names(), ["first ADD", "second ADD"]);
    assert_eq!(
        calls[0].1,
        json!({
            "cniVersion": "1.0.0", "name": "operators-net",
            "type": "first", "own": {"setting": 1},
        })
    );
    let second = &calls[1].1;
    assert_eq!(second["prevResult"]["ips"][0]["address"], "198.51.100.7/24");
    assert!(second.get("capabilities").is_none());
    assert_eq!(
        second["runtimeConfig"],
        json!({"portMappings": [{"hostPort": 8080, "containerPort": 80, "protocol": "tcp"}]})
    );
    let env = plugins.env("second.ADD");
    for line in [
        "CNI_COMMAND=ADD",
        "CNI_CONTAINERID=web",
        "CNI_IFNAME=eth0",
        "CNI_NETNS=/run/netns/web",
        "CNI_ARGS=IgnoreUnknown=1;K8S_POD_NAMESPACE=default;K8S_POD_NAME=web;K8S_POD_INFRA_CONTAINER_ID=web;K8S_POD_UID=uid-web",
    ] {
        assert!(env.lines().any(|l| l == line), "{line} in {env}");
    }
    assert!(
        env.contains(&format!("CNI_PATH={}", plugins.bin.display())),
        "{env}"
    );

    // Again, and after a restart: nothing is asked for a second time.
    assert_eq!(net.attach(&web, &ns).await.unwrap(), attachment);
    drop(net);
    // The plugins get the configuration the pod was attached with, also when
    // the operator has changed it since.
    plugins.configure("10-operator.conflist", &json!({"broken": true}));
    std::fs::remove_file(plugins.conf.join("10-operator.conflist")).unwrap();
    let net = node.open(&["web"]).await;
    assert_eq!(net.list().await, [attachment]);
    net.detach("web").await.unwrap();
    net.detach("web").await.unwrap();
    assert_eq!(
        plugins.call_names(),
        ["first ADD", "second ADD", "second DEL", "first DEL"]
    );
    for (_, input) in &plugins.calls()[2..] {
        assert_eq!(input["prevResult"]["dns"]["nameservers"][0], "192.0.2.53");
        assert_eq!(input["name"], "operators-net");
    }
    assert!(net.list().await.is_empty());
}

async fn a_plugin_that_fails_is_named_and_all_are_told_to_clean_up(node: &Node) {
    let plugins = Plugins::install(node, &["first", "second"]);
    plugins.configure("10-operator.conflist", &two_plugins());
    plugins.fail("second.ADD", true);
    let net = node.open(&[]).await;
    let ns = node.namespace("a");
    let error = net.attach(&pod("a"), &ns).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "the CNI plugin second failed on ADD: no luck (try later), code 11"
    );
    assert_eq!(
        plugins.call_names(),
        ["first ADD", "second ADD", "second DEL", "first DEL"]
    );
    assert!(net.list().await.is_empty());
    plugins.fail("second.ADD", false);
    net.attach(&pod("a"), &ns).await.unwrap();

    // While a plugin cannot clean up, the pod is not forgotten.
    plugins.fail("first.DEL", true);
    let error = net.detach("a").await.unwrap_err();
    assert!(error.to_string().contains("first failed on DEL"), "{error}");
    assert_eq!(ids(&net).await, ["a"]);
    plugins.fail("first.DEL", false);
    net.detach("a").await.unwrap();
    assert!(net.list().await.is_empty());
}

async fn at_the_start_the_plugins_clean_up_after_pods_that_are_gone(node: &Node) {
    let plugins = Plugins::install(node, &["first", "second"]);
    plugins.configure("10-operator.conflist", &two_plugins());
    let net = node.open(&[]).await;
    start(node, &net, &pod("a")).await;
    drop(net);
    node.drop_namespace("a");
    let net = node.open(&[]).await;
    assert!(net.list().await.is_empty());
    assert_eq!(plugins.call_names()[2..], ["second DEL", "first DEL"]);
    // The namespace does not exist, so there is none to name.
    assert!(plugins.env("first.DEL").lines().any(|l| l == "CNI_NETNS="));
}

async fn pods_from_before_the_plugins_keep_the_bridge(node: &Node) {
    let net = node.open(&[]).await;
    let (a, a_ips) = start(node, &net, &pod("a")).await;
    let (b, _) = start(node, &net, &pod_with_port("b", 8080, 80, PortProtocol::Tcp)).await;
    drop(net);
    let plugins = Plugins::install(node, &["first", "second"]);
    plugins.configure("10-operator.conflist", &two_plugins());

    let net = node.open(&["a", "b"]).await;
    let _server = node::serve(&a, Family::V4, 80);
    ask(&b, a_ips[0], 80).unwrap();
    assert_eq!(net.attach(&pod("a"), &a).await.unwrap().pod_ips(), a_ips);
    let (_, c_ips) = start(node, &net, &pod("c")).await;
    assert_eq!(c_ips[0].to_string(), "198.51.100.7");
    for id in ["a", "b", "c"] {
        net.detach(id).await.unwrap();
    }
    assert!(!run("ip", &["-o", "link"]).contains("cave0p"));
    assert!(!run("nft", &["list", "ruleset"]).contains("8080"));
    net.remove().await.unwrap();
    assert!(!run("ip", &["-o", "link"]).contains("cave0"));
}

async fn the_first_good_file_counts(node: &Node) {
    let plugins = Plugins::install(node, &["first"]);
    let single = |name: &str| json!({"cniVersion": "0.4.0", "name": name, "type": "first"});
    plugins.configure("00-notes.txt", &single("notes"));
    plugins.configure("20-later.conf", &single("later"));
    plugins.configure("10-sooner.conf", &single("sooner"));
    std::fs::write(plugins.conf.join("05-broken.conflist"), "{ half").unwrap();
    let net = node.open(&[]).await;
    let ns = node.namespace("a");
    let attachment = net.attach(&pod("a"), &ns).await.unwrap();
    assert_eq!(attachment.provider, Provider::Cni("sooner".into()));
    let warnings = net.warnings().await;
    assert!(
        warnings.iter().any(|w| w.contains("05-broken.conflist")),
        "{warnings:?}"
    );
}

async fn files_that_cannot_be_used_do_not_lead_to_the_bridge(node: &Node) {
    let plugins = Plugins::install(node, &[]);
    let refused = [
        ("{ half", "05-net.conflist"),
        (
            r#"{"cniVersion":"1.0.0","name":"n","plugins":[]}"#,
            "no plugins",
        ),
        (
            r#"{"cniVersion":"1.0.0","name":"a b","plugins":[{"type":"first"}]}"#,
            "name",
        ),
        (
            r#"{"cniVersion":"9.0.0","name":"n","plugins":[{"type":"first"}]}"#,
            "9.0.0",
        ),
        (
            r#"{"cniVersion":"1.0.0","name":"n","plugins":[{"type":"../first"}]}"#,
            "../first",
        ),
        (
            r#"{"cniVersion":"1.0.0","name":"n","plugins":[{"type":"first"}]}"#,
            "first is not in",
        ),
    ];
    for (text, expected) in refused {
        std::fs::write(plugins.conf.join("05-net.conflist"), text).unwrap();
        let error = NodeNetwork::open(node::config(&node.data_dir()), &[]).await;
        let error = error.unwrap_err().to_string();
        assert!(error.contains(expected), "{text}: {error}");
    }
    assert!(!run("ip", &["-o", "link"]).contains("cave0"));
}

/// A plugin that is one line of shell, for each command.
pub fn small_plugin(node: &Node, add: &str, del: &str, more: Value) -> NodeNetworkConfig {
    let plugins = Plugins::install(node, &["small"]);
    let script = format!(
        "#!/bin/sh\nid=$CNI_CONTAINERID\ncat > /dev/null\ncase $CNI_COMMAND in\nADD) {add} ;;\nDEL) {del} ;;\nesac\n"
    );
    std::fs::write(plugins.bin.join("small"), script).unwrap();
    let mut plugin = json!({"type": "small"});
    plugin
        .as_object_mut()
        .unwrap()
        .extend(more.as_object().unwrap().clone());
    let list = json!({"cniVersion": "1.0.0", "name": "small", "plugins": [plugin]});
    plugins.configure("10-small.conflist", &list);
    node::config(&node.data_dir())
}

pub const ADD: &str = "ip link add name v$id type veth peer name eth0 netns $CNI_NETNS && echo '{\"cniVersion\":\"1.0.0\",\"ips\":[{\"address\":\"198.51.100.7/24\"}]}'";
pub const DEL: &str = "ip link del v$id 2>/dev/null; true";

/// The usual order: a node starts, and the plugins are installed on it later.
async fn the_bridge_goes_when_plugins_take_over(node: &Node) {
    let before = node.snapshot();
    let net = node.open(&[]).await;
    start(
        node,
        &net,
        &pod_with_port("old", 8080, 80, PortProtocol::Tcp),
    )
    .await;
    drop(net);
    node.drop_namespace("old");
    let config = small_plugin(node, ADD, DEL, json!({}));
    let net = NodeNetwork::open(config, &[]).await.unwrap();
    node.assert_as(&before, "after the start with plugins");
    start(node, &net, &pod("new")).await;
}

/// While pods are on the bridge, the range is in use, so plugins that would
/// give out addresses of the same range have to wait for the last one.
async fn one_range_is_not_given_out_by_two(node: &Node) {
    let before = node.snapshot();
    let net = node.open(&[]).await;
    start(node, &net, &pod("old")).await;
    drop(net);
    let config = small_plugin(node, ADD, DEL, json!({"capabilities": {"ipRanges": true}}));
    let net = NodeNetwork::open(config, &["old".into()]).await.unwrap();
    let warnings = net.warnings().await;
    assert!(
        warnings.iter().any(|w| w.contains("default/old")),
        "{warnings:?}"
    );
    let ns = node.namespace("new");
    let error = net.attach(&pod("new"), &ns).await.unwrap_err();
    assert!(error.to_string().contains("default/old"), "{error}");
    assert_eq!(ids(&net).await, ["old"]);
    net.detach("old").await.unwrap();
    net.attach(&pod("new"), &ns).await.unwrap();
    net.detach("new").await.unwrap();
    node.drop_namespace("old");
    node.drop_namespace("new");
    node.assert_as(&before, "the bridge went with its last pod");
}

/// What a plugin has started ends with it.
async fn a_plugin_that_takes_too_long_is_ended_with_all_it_started(node: &Node) {
    let add = format!("(sleep 2; {ADD})");
    let mut config = small_plugin(node, &add, DEL, json!({}));
    config.program_timeout = std::time::Duration::from_secs(1);
    let net = NodeNetwork::open(config, &[]).await.unwrap();
    let ns = node.namespace("a");
    let error = net.attach(&pod("a"), &ns).await.unwrap_err();
    assert!(error.to_string().contains("within 1 seconds"), "{error}");
    std::thread::sleep(std::time::Duration::from_millis(1800));
    assert!(!run("ip", &["-n", "a", "-o", "link"]).contains("eth0"));
}

async fn a_namespace_that_has_a_network_is_left_alone(node: &Node) {
    let config = small_plugin(node, ADD, "ip -n $id link del eth0", json!({}));
    let net = NodeNetwork::open(config, &[]).await.unwrap();
    let ns = node.namespace("a");
    run(
        "ip",
        &[
            "link", "add", "name", "theirs", "type", "veth", "peer", "name", "eth0", "netns", "a",
        ],
    );
    let error = net.attach(&pod("a"), &ns).await.unwrap_err();
    assert!(error.to_string().contains("eth0"), "{error}");
    assert!(run("ip", &["-n", "a", "-o", "link"]).contains("eth0"));
    assert!(net.list().await.is_empty());
}

async fn one_pod_that_cannot_go_does_not_keep_the_others(node: &Node) {
    let del = "[ $id != a ] || { echo no >&2; exit 1; }; ip link del v$id 2>/dev/null; true";
    let config = small_plugin(node, ADD, del, json!({}));
    let net = NodeNetwork::open(config, &[]).await.unwrap();
    for id in ["a", "b", "c"] {
        start(node, &net, &pod(id)).await;
    }
    let error = net.retain(&[]).await.unwrap_err();
    assert!(error.to_string().contains("small failed on DEL"), "{error}");
    assert_eq!(ids(&net).await, ["a"]);
}

/// The plugins of the project itself, as an operator would set them up.
async fn the_real_plugins(node: &Node) {
    let dirs = ["/opt/cni/bin", "/usr/lib/cni"];
    let needed = ["bridge", "host-local", "portmap"];
    let bin = dirs
        .iter()
        .map(PathBuf::from)
        .find(|dir| needed.iter().all(|name| dir.join(name).is_file()));
    let Some(bin) = bin.filter(|_| node::installed("iptables")) else {
        node::leave_out("cni::the_real_plugins: left out: bridge, host-local, portmap or iptables is not installed");
        return;
    };
    // The newest version of the protocol that they and this module speak.
    let output = std::process::Command::new(bin.join("bridge"))
        .arg("--version")
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&[output.stdout, output.stderr].concat()).into_owned();
    let version = if said.contains("1.1.0") {
        "1.1.0"
    } else {
        "1.0.0"
    };
    let plugins = Plugins::install(node, &[]);
    let list = json!({
        "cniVersion": version,
        "name": "real",
        "plugins": [
            {
                "type": "bridge", "bridge": "real0", "isGateway": true, "ipMasq": true,
                "ipam": {
                    "type": "host-local",
                    "dataDir": node.data_dir().join("host-local"),
                    "routes": [{"dst": "0.0.0.0/0"}],
                },
                "capabilities": {"ipRanges": true},
            },
            {"type": "portmap", "capabilities": {"portMappings": true}},
        ],
    });
    plugins.configure("10-real.conflist", &list);
    let mut config = node::config(&node.data_dir());
    config.cni_bin_dirs = vec![bin];
    config.pod_cidrs = vec!["10.79.0.0/24".parse().unwrap()];
    let net = NodeNetwork::open(config, &[]).await.unwrap();
    let web = pod_with_port("web", 8080, 80, PortProtocol::Tcp);
    let (ns, ips) = start(node, &net, &web).await;
    let (other, _) = start(node, &net, &pod("other")).await;
    // The range of the node was handed to the plugin.
    assert!(ips[0].to_string().starts_with("10.79.0."), "{ips:?}");
    let _server = node::serve(&ns, Family::V4, 80);
    ask(&other, ips[0], 80).unwrap();
    ask(node.outside(), node.address(Family::V4), 8080).unwrap();
    let _outside = node::serve(node.outside(), Family::V4, 81);
    let seen = ask(&ns, node.outside_address(Family::V4), 81).unwrap();
    assert_eq!(seen, node.address(Family::V4).to_string());
    net.detach("web").await.unwrap();
    assert!(ask(node.outside(), node.address(Family::V4), 8080).is_err());
    net.detach("other").await.unwrap();
    assert!(net.list().await.is_empty());
}

node_tests! { once:
    the_plugins_of_the_operator_are_used,
    a_plugin_that_fails_is_named_and_all_are_told_to_clean_up,
    at_the_start_the_plugins_clean_up_after_pods_that_are_gone,
    pods_from_before_the_plugins_keep_the_bridge,
    the_first_good_file_counts,
    files_that_cannot_be_used_do_not_lead_to_the_bridge,
    the_bridge_goes_when_plugins_take_over,
    one_range_is_not_given_out_by_two,
    a_plugin_that_takes_too_long_is_ended_with_all_it_started,
    a_namespace_that_has_a_network_is_left_alone,
    one_pod_that_cannot_go_does_not_keep_the_others,
    the_real_plugins,
}
