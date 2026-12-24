// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The same questions to the rules of kube-proxy 1.38.0 (Apache-2.0) in its
//! nftables mode, on the same node with the same objects.

use super::cluster_support::programs::{KUBE_PROXY, Running, get};
use super::*;
use k8s_openapi::api::core::v1::Node;
use std::collections::BTreeMap;
use std::process::Command;

const LONG: &str = "a-name-with-as-many-letters-as-a-service-can-have-in-kubernetes";

/// Service, what is special about it, and its endpoints. Each has a node
/// port `30000 + 10 * n` and a ClusterIP `192.0.2.<100 + n>`.
fn services() -> Vec<(&'static str, Value, Value)> {
    let ready = |e: Value, ready: bool, serving: bool, terminating: bool| {
        let state = json!({ "ready": ready, "serving": serving, "terminating": terminating });
        with(e, "conditions", state)
    };
    let zone = |e: Value, zone: &str| with(e, "hints", json!({ "forZones": [{ "name": zone }] }));
    let node = |e: Value, node: &str| with(e, "hints", json!({ "forNodes": [{ "name": node }] }));
    let local = json!({ "externalTrafficPolicy": "Local" });
    let inner = json!({ "internalTrafficPolicy": "Local" });
    let ranges = |net: &str| json!({ "loadBalancerSourceRanges": [net] });
    vec![
        ("two", json!({}), json!([pod(0), pod(1)])),
        ("one", json!({}), json!([pod(1)])),
        ("far", json!({}), json!([far()])),
        ("none", json!({}), json!([])),
        (LONG, json!({}), json!([pod(1)])),
        ("local", local.clone(), json!([pod(0), far()])),
        ("local-far", local.clone(), json!([far()])),
        ("local-none", local, json!([])),
        ("inner", inner.clone(), json!([pod(1), far()])),
        ("inner-far", inner, json!([far()])),
        (
            "ending",
            json!({}),
            json!([
                ready(pod(0), false, true, true),
                ready(pod(1), false, false, true)
            ]),
        ),
        (
            "ending-and-ready",
            json!({}),
            json!([ready(pod(0), false, true, true), pod(1)]),
        ),
        (
            "local-ending",
            json!({ "externalTrafficPolicy": "Local" }),
            json!([ready(pod(0), false, true, true), far()]),
        ),
        (
            "unready",
            json!({}),
            json!([ready(pod(0), false, false, false)]),
        ),
        ("may-come", ranges("203.0.113.0/24"), json!([pod(1)])),
        ("may-not", ranges("192.0.2.0/24"), json!([pod(1)])),
        ("may-not-none", ranges("192.0.2.0/24"), json!([])),
        ("other-family", ranges("2001:db8::/32"), json!([pod(1)])),
        (
            "zones",
            json!({}),
            json!([zone(pod(0), "here"), zone(pod(1), "there")]),
        ),
        (
            "zones-elsewhere",
            json!({}),
            json!([zone(pod(0), "there"), zone(pod(1), "there")]),
        ),
        (
            "zones-of-some",
            json!({}),
            json!([zone(pod(0), "here"), pod(1)]),
        ),
        (
            "nodes",
            json!({}),
            json!([node(pod(1), "node-a"), node(far(), "node-b")]),
        ),
        (
            "nodes-elsewhere",
            json!({}),
            json!([node(pod(1), "node-c"), node(far(), "node-b")]),
        ),
    ]
}

fn cluster_ip(n: usize) -> String {
    format!("192.0.2.{}", 100 + n)
}

/// The addresses of a load balancer and of `externalIPs`.
fn outside_ips(n: usize) -> [String; 2] {
    [140, 180].map(|start| format!("198.51.100.{}", start + n))
}

async fn put_objects(client: &kube::Client) {
    let node = json!({
        "metadata": { "name": "node-a", "labels": { "topology.kubernetes.io/zone": "here" } },
        "status": { "addresses": [{ "type": "InternalIP", "address": "203.0.113.1" }] },
    });
    let node: Node = serde_json::from_value(node).unwrap();
    let nodes: Api<Node> = Api::all(client.clone());
    let params = PostParams::default();
    let mut there = nodes.create(&params, &node).await.unwrap();
    there.status = node.status;
    let status = nodes.replace_status("node-a", &params, &there).await;
    status.unwrap();
    put_namespace(client, "shop").await;
    for (n, (name, more, endpoints)) in services().into_iter().enumerate() {
        let [balancer, external] = outside_ips(n);
        let mut spec = json!({
            "type": "LoadBalancer", "clusterIP": cluster_ip(n), "externalIPs": [external],
            "ports": [
                { "name": "http", "port": 80, "nodePort": 30000 + 10 * n },
                { "name": "talk", "port": 53, "protocol": "UDP", "nodePort": 30001 + 10 * n },
            ],
        });
        let more = more.as_object().unwrap().clone();
        spec.as_object_mut().unwrap().extend(more);
        if spec["externalTrafficPolicy"] == "Local" {
            spec["healthCheckNodePort"] = json!(30002 + 10 * n);
        }
        put_service(client, "shop", name, spec).await;
        put_ingress(client, "shop", name, json!([{ "ip": balancer }])).await;
        put_endpoints(client, name, endpoints).await;
    }
}

async fn put_endpoints(client: &kube::Client, name: &str, endpoints: Value) {
    let ports = json!([
        { "name": "http", "port": 80 },
        { "name": "talk", "port": 80, "protocol": "UDP" },
    ]);
    put_slice(client, "shop", name, "a", "IPv4", ports, endpoints).await;
}

type Answers = BTreeMap<String, String>;

/// Who answers, and which address of the client they see.
fn all_answers(net: &Arc<Net>) -> Answers {
    let mut questions = Vec::new();
    for (n, (name, _, _)) in services().into_iter().enumerate() {
        let [balancer, external] = outside_ips(n);
        let (port, talk) = (30000 + 10 * n, 30001 + 10 * n);
        for from in ["pod0", "pod2", "node", "outside"] {
            for (what, to) in [
                ("cluster", format!("{}:80", cluster_ip(n))),
                ("another port", format!("{}:81", cluster_ip(n))),
                ("balancer", format!("{balancer}:80")),
                ("external", format!("{external}:80")),
                ("node port", format!("203.0.113.1:{port}")),
                ("node port of the bridge", format!("10.77.0.1:{port}")),
            ] {
                questions.push((format!("{name} {what} from {from}"), from, to, false));
            }
            for (what, to) in [
                ("cluster", format!("{}:53", cluster_ip(n))),
                ("node port", format!("203.0.113.1:{talk}")),
            ] {
                questions.push((format!("{name} udp {what} from {from}"), from, to, true));
            }
        }
        let to = format!("127.0.0.1:{port}");
        questions.push((format!("{name} node port on localhost"), "node", to, false));
        let health = format!("203.0.113.1:{}", 30002 + 10 * n);
        questions.push((format!("{name} health"), "outside", health, false));
    }
    let questions = std::sync::Mutex::new(questions.into_iter());
    let answers = std::sync::Mutex::new(Answers::new());
    std::thread::scope(|scope| {
        for _ in 0..32 {
            scope.spawn(|| {
                loop {
                    let next = questions.lock().unwrap().next();
                    let Some((what, from, to, is_udp)) = next else {
                        break;
                    };
                    let answer = match what.ends_with(" health") {
                        true => health(net, &to),
                        false => who_and_from(net, from, &to, is_udp),
                    };
                    answers.lock().unwrap().insert(what, answer);
                }
            });
        }
    });
    answers.into_inner().unwrap()
}

fn who_and_from(net: &Net, from: &str, to: &str, is_udp: bool) -> String {
    let mut answers = std::collections::BTreeSet::new();
    for _ in 0..30 {
        let answer = match is_udp {
            true => net.ask_udp(from, to),
            false => net.ask(from, to),
        };
        match answer {
            Ok(answer) => answers.insert(answer),
            Err(error) => {
                answers.insert(format!("{error:?}"));
                break;
            }
        };
    }
    answers.into_iter().collect::<Vec<_>>().join(", ")
}

/// Status, number of endpoints and the body.
fn health(net: &Net, to: &str) -> String {
    match net.http("outside", to) {
        Ok(answer) => {
            let is_wanted = |line: &&str| {
                let line = line.to_lowercase();
                line.starts_with("http/") || line.starts_with("x-") || line.starts_with("content-t")
            };
            let (head, body) = answer.split_once("\r\n\r\n").unwrap();
            let mut head: Vec<&str> = head.lines().filter(is_wanted).collect();
            head.sort_by_key(|line| line.to_lowercase());
            let body: String = body.split_whitespace().collect();
            format!("{head:?} {body}")
        }
        Err(error) => format!("{error:?}"),
    }
}

/// Flows of datagrams that go on while their services change.
async fn flows(net: &Arc<Net>, client: &kube::Client) -> Answers {
    let flows = [
        ("cluster", "pod2", "192.0.2.90:53"),
        ("node port", "outside", "203.0.113.1:31001"),
        ("external", "outside", "198.51.100.232:53"),
    ];
    let flows = flows.into_iter().enumerate();
    let flows = flows.map(|(n, (name, from, to))| async move {
        let service = format!("flow{n}");
        let spec = json!({
            "type": "NodePort", "clusterIP": format!("192.0.2.{}", 90 + n),
            "externalIPs": [format!("198.51.100.{}", 230 + n)],
            "ports": [{ "name": "talk", "port": 53, "protocol": "UDP", "nodePort": 31000 + n }],
        });
        put_service(client, "shop", &service, spec.clone()).await;
        put_endpoints(client, &service, json!([pod(0)])).await;
        let connect = move || {
            let socket = UdpSocket::bind("0.0.0.0:0").unwrap();
            socket.connect(to).unwrap();
            Arc::new(socket)
        };
        let socket = net.inside(from, connect).join().unwrap();
        let mut seen = Vec::new();
        let mut after = async |what: &str| {
            // Long enough for both to load the rules.
            tokio::time::sleep(3 * SECOND / 2).await;
            let socket = Arc::clone(&socket);
            let answer = tokio::task::spawn_blocking(move || talk_udp(&socket));
            let answer = match answer.await.unwrap() {
                Ok(answer) => answer.split(' ').next().unwrap().to_string(),
                Err(error) => format!("{error:?}"),
            };
            seen.push((format!("flow {name} {what}"), answer));
        };
        after("with pod0").await;
        put_endpoints(client, &service, json!([pod(1)])).await;
        after("with pod1").await;
        put_endpoints(client, &service, json!([])).await;
        after("with nobody").await;
        put_endpoints(client, &service, json!([pod(0)])).await;
        after("with pod0 again").await;
        delete::<Service>(client, "shop", &service).await;
        after("without the service").await;
        put_service(client, "shop", &service, spec).await;
        after("with the service again").await;
        delete::<Service>(client, "shop", &service).await;
        delete::<EndpointSlice>(client, "shop", &format!("{service}-a")).await;
        seen
    });
    let seen = futures::future::join_all(flows).await;
    seen.into_iter().flatten().collect()
}

#[test]
fn it_does_what_kube_proxy_does() {
    let test = "it_does_what_kube_proxy_does";
    on_a_node(test, 3, move |net| async move {
        let program = tokio::task::spawn_blocking(|| get(&KUBE_PROXY)).await;
        let program = match program.unwrap() {
            Ok(program) => program,
            Err(why) => return println!("LEFT OUT {test}: {why}"),
        };
        let api = match RealApi::start("kube-proxy").await {
            Ok(api) => api,
            Err(why) => return println!("LEFT OUT {test}: {why}"),
        };
        for i in 0..3 {
            net.serve(&format!("pod{i}"), 80, &format!("pod{i}"));
        }
        net.serve("far", 80, "far");
        // Every refusal arrives, also when there are many at a time.
        let all = "net.ipv4.icmp_ratelimit=0";
        net.exec("node", &["sysctl", "-qw", all], "").unwrap();
        let client = api.client();
        put_objects(&client).await;

        let config = config(&net);
        let rules = Rules::start(client.clone(), config.clone()).await;
        let mut ours = all_answers(&net);
        ours.extend(flows(&net, &client).await);
        rules.stop().await;
        service_rules::clean_up(&config).await.unwrap();

        let running = Running::start(
            Command::new(program)
                .arg(format!("--kubeconfig={}", api.kubeconfig().display()))
                .args(["--proxy-mode=nftables", "--hostname-override=node-a"])
                .args(["--cluster-cidr=10.77.0.0/24"])
                // Without this only on the first address of the node.
                .arg("--nodeport-addresses=203.0.113.0/24,10.77.0.0/24")
                // These are for the whole machine.
                .args(["--conntrack-max-per-core=0", "--conntrack-min=0"])
                .args(["--conntrack-tcp-timeout-established=0"])
                .args(["--conntrack-tcp-timeout-close-wait=0"]),
            api.folder().join("kube-proxy.log"),
        )
        .unwrap();
        let start = Instant::now();
        let first = format!("{}:80", cluster_ip(1));
        while net.ask("pod2", &first).is_err() {
            assert!(start.elapsed() < 30 * SECOND, "{}", running.said());
            tokio::time::sleep(SECOND / 10).await;
        }
        tokio::time::sleep(SECOND).await;
        let mut theirs = all_answers(&net);
        theirs.extend(flows(&net, &client).await);

        let mut different = Vec::new();
        for (what, answer) in &ours {
            if *answer != theirs[what] {
                different.push(format!(
                    "{what}\n  ours: {answer}\n  kube-proxy: {}",
                    theirs[what]
                ));
            }
        }
        println!("{} questions, {} different", ours.len(), different.len());
        assert!(different.is_empty(), "{}", different.join("\n"));
    });
}
