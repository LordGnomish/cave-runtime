// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The addresses of services, on nodes made of network namespaces with small
//! servers in them. What each kind of service does is that of kube-proxy
//! (kubernetes/kubernetes v1.36.0, pkg/proxy, Apache-2.0).

#[path = "../../../networking/cave-dns/tests/cluster_support/mod.rs"]
mod cluster_support;
#[path = "service_rules/net.rs"]
mod net;

use cave_kube_proxy::service_rules::{self, ServiceRulesConfig, ServiceRulesError, rights};
use cluster_support::real::RealApi;
use cluster_support::small::SmallApi;
use cluster_support::{delete, put_ingress, put_namespace, put_service, put_slice};
use k8s_openapi::api::core::v1::{Node, Service};
use k8s_openapi::api::discovery::v1::EndpointSlice;
use kube::api::{Api, PostParams};
use net::{Net, WAIT, run, talk, talk_udp};
use serde_json::{Value, json};
use std::io::ErrorKind;
use std::net::UdpSocket;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

const SECOND: Duration = Duration::from_secs(1);
const TABLE: &str = "table inet cave_services";
/// The test that keeps half of the processor busy, for as long as it runs.
const BUSY: &str = "no_new_connection_is_lost_in_thousands_of_changes";

/// Runs the test on a node of its own, or says why not.
fn on_a_node<F, Fut>(test: &str, pods: usize, body: F)
where
    F: FnOnce(Arc<Net>) -> Fut + Send + 'static,
    Fut: Future<Output = ()>,
{
    // The tests run side by side, and some of them allow a change one second. So
    // the busy one waits for the others, and they wait for it.
    static PROCESSOR: RwLock<()> = RwLock::new(());
    let (_beside, _alone) = match test == BUSY {
        true => (None, Some(PROCESSOR.write())),
        false => (Some(PROCESSOR.read()), None),
    };
    // What the program says is shown with a test that fails.
    let _ = tracing_subscriber::fmt()
        .with_max_level(tracing_subscriber::filter::LevelFilter::INFO)
        .with_writer(std::io::stderr)
        .try_init();
    let net = match Net::new(pods) {
        Ok(net) => Arc::new(net),
        Err(why) => return println!("LEFT OUT {test}: {why}"),
    };
    let its = Arc::clone(&net);
    let work = move || {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(body(its));
    };
    if let Err(panic) = net.inside("node", work).join() {
        std::panic::resume_unwind(panic);
    }
}

fn config(net: &Net) -> ServiceRulesConfig {
    let mut config = ServiceRulesConfig::new("node-a");
    config.pod_ranges = vec![
        "10.77.0.0/24".parse().unwrap(),
        "fd77::/64".parse().unwrap(),
    ];
    config.lock_file = format!("/run/{}.lock", net.name("rules")).into();
    config.http_listen = Some(([127, 0, 0, 1], 10256).into());
    config
}

struct Rules {
    stop: Option<oneshot::Sender<()>>,
    task: JoinHandle<Result<(), ServiceRulesError>>,
}

impl Rules {
    async fn start(client: kube::Client, config: ServiceRulesConfig) -> Self {
        let (stop, stopped) = oneshot::channel::<()>();
        let task = tokio::spawn(service_rules::run(client, config, async move {
            let _ = stopped.await;
        }));
        let start = Instant::now();
        while http(10256, "/ready").await.0 != 200 {
            assert!(!task.is_finished(), "it ended: {:?}", task.await);
            assert!(start.elapsed() < 20 * SECOND, "not ready");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let stop = Some(stop);
        Self { stop, task }
    }

    async fn stop(mut self) {
        let _ = self.stop.take().unwrap().send(());
        let ended = tokio::time::timeout(5 * SECOND, &mut self.task).await;
        ended.expect("it stops").unwrap().unwrap();
    }

    /// Ends it in the middle of whatever it does.
    async fn kill(self) {
        self.task.abort();
        let _ = self.task.await;
        // The tasks it started end a moment later.
        while http(10256, "/health").await.0 != 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

/// Status and body of an answer on the node itself; 0 when there is none.
async fn http(port: u16, path: &str) -> (u16, String) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let Ok(mut stream) = tokio::net::TcpStream::connect(("127.0.0.1", port)).await else {
        return (0, String::new());
    };
    let request = format!("GET {path} HTTP/1.1\r\nHost: node\r\nConnection: close\r\n\r\n");
    if stream.write_all(request.as_bytes()).await.is_err() {
        return (0, String::new());
    }
    let mut answer = String::new();
    let _ = stream.read_to_string(&mut answer).await;
    let status = answer.split(' ').nth(1).and_then(|s| s.parse().ok());
    (status.unwrap_or(0), answer)
}

/// How long a change can take: a second, or as many as `CAVE_TEST_PATIENCE`
/// says, for a machine that is only emulated.
fn patience() -> Duration {
    let seconds = std::env::var("CAVE_TEST_PATIENCE").ok();
    SECOND * seconds.and_then(|s| s.parse().ok()).unwrap_or(1)
}

/// Asks until the answer is right, as long as [`patience`] allows.
fn soon<T: PartialEq + std::fmt::Debug>(expected: T, mut ask: impl FnMut() -> T) {
    let start = Instant::now();
    loop {
        let began = start.elapsed();
        let answer = ask();
        if answer == expected {
            return;
        }
        assert!(
            began < patience(),
            "{answer:?} and not {expected:?} after {began:?}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The pod with this number, on this node.
fn pod(number: usize) -> Value {
    json!({ "addresses": [format!("10.77.0.{}", 11 + number)], "nodeName": "node-a" })
}

/// The computer `far`, as a pod of another node.
fn far() -> Value {
    json!({ "addresses": ["198.51.100.2"], "nodeName": "node-b" })
}

fn with(mut endpoint: Value, key: &str, value: Value) -> Value {
    endpoint[key] = value;
    endpoint
}

fn http_port() -> Value {
    json!([{ "name": "http", "port": 80 }])
}

fn named(names: &[&str]) -> Vec<String> {
    names.iter().map(|n| n.to_string()).collect()
}

/// An apiserver with the namespace `shop`, and servers in all pods.
async fn begin(net: &Net, pods: usize) -> (SmallApi, kube::Client) {
    for i in 0..pods {
        net.serve(&format!("pod{i}"), 80, &format!("pod{i}"));
    }
    net.serve("far", 80, "far");
    let api = SmallApi::start();
    let client = api.client();
    put_namespace(&client, "shop").await;
    (api, client)
}

async fn endpoints(client: &kube::Client, service: &str, endpoints: Value) {
    put_slice(client, "shop", service, "a", "IPv4", http_port(), endpoints).await;
}

#[test]
fn every_address_of_a_service() {
    on_a_node("every_address_of_a_service", 3, |net| async move {
        let (_api, client) = begin(&net, 3).await;
        let spec = json!({
            "type": "LoadBalancer", "clusterIP": "192.0.2.10",
            "externalIPs": ["198.51.100.201"],
            "ports": [
                { "name": "http", "port": 80, "targetPort": 80, "nodePort": 30080 },
                { "name": "talk", "port": 5353, "protocol": "UDP", "nodePort": 30053 },
                { "name": "other", "port": 81, "nodePort": 30081 },
            ],
        });
        put_service(&client, "shop", "web", spec).await;
        put_ingress(&client, "shop", "web", json!([{ "ip": "198.51.100.200" }])).await;
        let ports = json!([
            { "name": "http", "port": 80 },
            { "name": "talk", "port": 80, "protocol": "UDP" },
        ]);
        let both = json!([pod(0), pod(1)]);
        put_slice(&client, "shop", "web", "a", "IPv4", ports, both).await;
        let ports = json!([{ "name": "other", "port": 80 }]);
        put_slice(&client, "shop", "web", "b", "IPv4", ports, json!([pod(2)])).await;
        let rules = Rules::start(client, config(&net)).await;

        let both = named(&["pod0", "pod1"]);
        for (from, to) in [
            // From a pod beside, from one of the two, and from the node.
            ("pod2", "192.0.2.10:80"),
            ("pod0", "192.0.2.10:80"),
            ("node", "192.0.2.10:80"),
            ("outside", "198.51.100.200:80"),
            ("outside", "198.51.100.201:80"),
            ("pod2", "198.51.100.200:80"),
            ("node", "198.51.100.201:80"),
            // The port of the node on any of its addresses.
            ("outside", "203.0.113.1:30080"),
            ("outside", "10.77.0.1:30080"),
            ("node", "203.0.113.1:30080"),
            ("pod0", "10.77.0.1:30080"),
        ] {
            assert_eq!(net.who(from, to, 25), both, "{from} to {to}");
        }
        assert_eq!(net.who("pod0", "192.0.2.10:81", 3), named(&["pod2"]));
        assert_eq!(net.who("outside", "203.0.113.1:30081", 3), named(&["pod2"]));
        for (from, to) in [
            ("pod2", "192.0.2.10:5353"),
            ("pod0", "192.0.2.10:5353"),
            ("node", "192.0.2.10:5353"),
            ("outside", "203.0.113.1:30053"),
            ("outside", "198.51.100.200:5353"),
        ] {
            let answer = net.ask_udp(from, to).unwrap();
            assert!(answer.starts_with("pod"), "{from} to {to}: {answer}");
        }
        // The way back leads over this node, also from another one.
        let answer = net.ask("outside", "203.0.113.1:30081").unwrap();
        assert_eq!(answer, "pod2 10.77.0.1");
        // A client that is not in the cluster and has a route to it.
        let answer = net.ask("outside", "192.0.2.10:81").unwrap();
        assert_eq!(answer, "pod2 10.77.0.1");
        rules.stop().await;
    });
}

/// The answer of a pod to itself, without the rules of the pod network.
#[test]
fn a_pod_reaches_itself_through_its_service() {
    on_a_node(
        "a_pod_reaches_itself_through_its_service",
        1,
        |net| async move {
            let (_api, client) = begin(&net, 1).await;
            net.nft("delete table inet cave0_pods").unwrap();
            let spec = json!({ "clusterIP": "192.0.2.10", "ports": http_port() });
            put_service(&client, "shop", "web", spec).await;
            endpoints(&client, "web", json!([pod(0)])).await;
            let _rules = Rules::start(client, config(&net)).await;
            let answer = net.ask("pod0", "192.0.2.10:80").unwrap();
            assert_eq!(answer, "pod0 10.77.0.1");
        },
    );
}

#[test]
fn the_policies_for_traffic() {
    on_a_node("the_policies_for_traffic", 2, |net| async move {
        let (_api, client) = begin(&net, 2).await;
        let spec = |ip: &str, node_port: u16, kind: &str| {
            json!({
                "type": "NodePort", "clusterIP": ip, kind: "Local",
                "externalIPs": [format!("198.51.100.{}", node_port - 30000)],
                "ports": [{ "name": "http", "port": 80, "nodePort": node_port }],
            })
        };
        let external = "externalTrafficPolicy";
        put_service(&client, "shop", "out", spec("192.0.2.10", 30210, external)).await;
        endpoints(&client, "out", json!([pod(0), far()])).await;
        put_service(&client, "shop", "away", spec("192.0.2.11", 30211, external)).await;
        endpoints(&client, "away", json!([far()])).await;
        let internal = "internalTrafficPolicy";
        put_service(&client, "shop", "in", spec("192.0.2.12", 30212, internal)).await;
        endpoints(&client, "in", json!([pod(0), far()])).await;
        put_service(
            &client,
            "shop",
            "in-away",
            spec("192.0.2.13", 30213, internal),
        )
        .await;
        endpoints(&client, "in-away", json!([far()])).await;
        let _rules = Rules::start(client, config(&net)).await;

        // From outside only to this node, and the pod sees who it is.
        for to in ["203.0.113.1:30210", "198.51.100.210:80"] {
            assert_eq!(net.who("outside", to, 12), named(&["pod0"]));
            assert_eq!(net.ask("outside", to).unwrap(), "pod0 203.0.113.2");
        }
        // Everywhere from pods and from the node.
        let all = named(&["far", "pod0"]);
        for from in ["pod1", "node"] {
            for to in ["203.0.113.1:30210", "198.51.100.210:80", "192.0.2.10:80"] {
                assert_eq!(net.who(from, to, 25), all, "{from} to {to}");
            }
            assert_eq!(net.who(from, "203.0.113.1:30211", 3), named(&["far"]));
        }
        // Nobody here: silence, so that the balancer in front goes elsewhere.
        let answer = net.ask("outside", "203.0.113.1:30211");
        assert_eq!(answer, Err(ErrorKind::TimedOut));

        assert_eq!(net.who("pod1", "192.0.2.12:80", 12), named(&["pod0"]));
        assert_eq!(net.who("outside", "203.0.113.1:30212", 25), all);
        assert_eq!(net.ask("pod1", "192.0.2.13:80"), Err(ErrorKind::TimedOut));
        assert_eq!(net.who("outside", "203.0.113.1:30213", 3), named(&["far"]));
    });
}

#[test]
fn a_service_without_endpoints_is_refused() {
    on_a_node(
        "a_service_without_endpoints_is_refused",
        1,
        |net| async move {
            let (_api, client) = begin(&net, 1).await;
            let spec = json!({
                "type": "LoadBalancer", "clusterIP": "192.0.2.10",
                "externalIPs": ["198.51.100.201"],
                "ports": [
                    { "name": "http", "port": 80, "nodePort": 30080 },
                    { "name": "talk", "port": 53, "protocol": "UDP", "nodePort": 30053 },
                ],
            });
            put_service(&client, "shop", "web", spec).await;
            put_ingress(&client, "shop", "web", json!([{ "ip": "198.51.100.200" }])).await;
            let spec = json!({ "clusterIP": "192.0.2.11", "ports": http_port() });
            put_service(&client, "shop", "full", spec).await;
            endpoints(&client, "full", json!([pod(0)])).await;
            let not_ready = json!([with(pod(0), "conditions", json!({ "ready": false }))]);
            endpoints(&client, "web", not_ready).await;
            let _rules = Rules::start(client.clone(), config(&net)).await;

            let refused = Err(ErrorKind::ConnectionRefused);
            let start = Instant::now();
            for (from, to) in [
                ("pod0", "192.0.2.10:80"),
                ("node", "192.0.2.10:80"),
                ("outside", "198.51.100.200:80"),
                ("outside", "198.51.100.201:80"),
                ("outside", "203.0.113.1:30080"),
                ("pod0", "10.77.0.1:30080"),
                // A port that the service does not have.
                ("pod0", "192.0.2.11:81"),
                ("node", "192.0.2.11:81"),
            ] {
                assert_eq!(net.ask(from, to), refused, "{from} to {to}");
            }
            for (from, to) in [
                ("pod0", "192.0.2.10:53"),
                ("node", "192.0.2.10:53"),
                ("outside", "203.0.113.1:30053"),
                ("pod0", "192.0.2.11:80"),
            ] {
                let answer = net.ask_udp(from, to);
                // The node hears it from its own kernel, in other words.
                let here = from == "node" && answer == Err(ErrorKind::PermissionDenied);
                assert!(
                    here || answer == refused,
                    "{from} to {to} with UDP: {answer:?}"
                );
            }
            assert!(start.elapsed() < WAIT, "refused and not left waiting");
            // And answered as soon as there is one.
            endpoints(&client, "web", json!([pod(0)])).await;
            soon(Ok("pod0 10.77.0.11".replace(".11", ".1")), || {
                net.ask("pod0", "192.0.2.10:80")
            });
            delete::<Service>(&client, "shop", "web").await;
            soon(false, || net.list(TABLE).unwrap().contains("192.0.2.10"));
            assert!(!net.list(TABLE).unwrap().contains("30080"));
        },
    );
}

#[test]
fn endpoints_that_are_ending() {
    on_a_node("endpoints_that_are_ending", 3, |net| async move {
        let (_api, client) = begin(&net, 3).await;
        let spec = json!({ "clusterIP": "192.0.2.10", "ports": http_port() });
        put_service(&client, "shop", "web", spec).await;
        let conditions = |ready: bool, serving: bool, terminating: bool| json!({ "ready": ready, "serving": serving, "terminating": terminating });
        let ending = with(pod(0), "conditions", conditions(false, true, true));
        let ended = with(pod(1), "conditions", conditions(false, false, true));
        endpoints(&client, "web", json!([ending, ended, pod(2)])).await;
        let _rules = Rules::start(client.clone(), config(&net)).await;
        assert_eq!(net.who("node", "192.0.2.10:80", 12), named(&["pod2"]));
        // The last ones that still work are better than none.
        endpoints(&client, "web", json!([ending, ended])).await;
        soon(named(&["pod0"]), || net.who("node", "192.0.2.10:80", 12));
        endpoints(&client, "web", json!([ended])).await;
        soon(named(&["ConnectionRefused"]), || {
            net.who("node", "192.0.2.10:80", 2)
        });
    });
}

#[test]
fn hints_keep_traffic_near() {
    on_a_node("hints_keep_traffic_near", 3, |net| async move {
        let (_api, client) = begin(&net, 3).await;
        let nodes: Api<Node> = Api::all(client.clone());
        let node = |zone: &str| -> Node {
            let labels = json!({ "topology.kubernetes.io/zone": zone });
            let metadata = json!({ "name": "node-a", "labels": labels });
            serde_json::from_value(json!({ "metadata": metadata })).unwrap()
        };
        let params = PostParams::default();
        nodes.create(&params, &node("north")).await.unwrap();
        let hint = |i: usize, zone: &str, node: &str| {
            let hints = json!({ "forZones": [{ "name": zone }], "forNodes": [{ "name": node }] });
            with(pod(i), "hints", hints)
        };
        let zones =
            |i: usize, zone: &str| with(pod(i), "hints", json!({ "forZones": [{ "name": zone }] }));
        for (name, ip) in [
            ("zones", "192.0.2.10"),
            ("nodes", "192.0.2.11"),
            ("some", "192.0.2.12"),
        ] {
            let spec = json!({ "clusterIP": ip, "ports": http_port() });
            put_service(&client, "shop", name, spec).await;
        }
        let by_zone = json!([zones(0, "north"), zones(1, "south"), zones(2, "north")]);
        endpoints(&client, "zones", by_zone).await;
        let by_node = json!([hint(0, "north", "node-b"), hint(1, "south", "node-a")]);
        endpoints(&client, "nodes", by_node).await;
        // One without a hint: none counts.
        endpoints(&client, "some", json!([zones(0, "north"), pod(1)])).await;
        let _rules = Rules::start(client, config(&net)).await;
        let who = |ip: &str| net.who("node", &format!("{ip}:80"), 25);
        assert_eq!(who("192.0.2.10"), named(&["pod0", "pod2"]));
        assert_eq!(who("192.0.2.11"), named(&["pod1"]));
        assert_eq!(who("192.0.2.12"), named(&["pod0", "pod1"]));
        // Another zone, and one that nobody serves.
        for (zone, expected) in [
            ("south", vec!["pod1"]),
            ("west", vec!["pod0", "pod1", "pod2"]),
        ] {
            nodes.replace("node-a", &params, &node(zone)).await.unwrap();
            soon(named(&expected), || who("192.0.2.10"));
        }
    });
}

#[test]
fn a_client_stays_with_its_endpoint() {
    on_a_node("a_client_stays_with_its_endpoint", 4, |net| async move {
        let (_api, client) = begin(&net, 4).await;
        let service = |seconds: u32| {
            json!({
                "clusterIP": "192.0.2.10", "ports": http_port(),
                "sessionAffinity": "ClientIP",
                "sessionAffinityConfig": { "clientIP": { "timeoutSeconds": seconds } },
            })
        };
        put_service(&client, "shop", "web", service(100)).await;
        let all = json!([pod(0), pod(1), pod(2)]);
        endpoints(&client, "web", all.clone()).await;
        let mut quiet = config(&net);
        quiet.http_listen = Some(([127, 0, 0, 1], 10256).into());
        let rules = Rules::start(client.clone(), quiet.clone()).await;
        let to = "192.0.2.10:80";
        let mut first = net.who("outside", to, 20);
        assert_eq!(first.len(), 1, "{first:?}");
        // It does not matter that this program was gone, or that there are
        // more endpoints now.
        rules.kill().await;
        assert_eq!(net.who("outside", to, 10), first);
        let _rules = Rules::start(client.clone(), quiet).await;
        assert_eq!(net.who("outside", to, 10), first);
        endpoints(&client, "web", json!([pod(0), pod(1), pod(2), pod(3)])).await;
        soon(true, || net.list(TABLE).unwrap().contains("10.77.0.14"));
        assert_eq!(net.who("outside", to, 10), first);

        // When the endpoint is gone it is another one, and that stays.
        let gone: usize = first[0][3..].parse().unwrap();
        let rest: Vec<Value> = (0..4).filter(|i| *i != gone).map(pod).collect();
        endpoints(&client, "web", json!(rest)).await;
        let address = format!("dnat ip to 10.77.0.{}:80", 11 + gone);
        soon(false, || net.list(TABLE).unwrap().contains(&address));
        first = net.who("outside", to, 10);
        assert_eq!(first.len(), 1, "{first:?}");

        // A shorter time holds from the next connection on.
        put_service(&client, "shop", "web", service(1)).await;
        soon(true, || net.list(TABLE).unwrap().contains("timeout 1s"));
        assert_eq!(net.who("outside", to, 10), first);
        let mut seen = std::collections::BTreeSet::new();
        for _ in 0..12 {
            std::thread::sleep(Duration::from_millis(1300));
            seen.extend(net.who("outside", to, 1));
            if seen.len() > 1 {
                return;
            }
        }
        panic!("always {seen:?}");
    });
}

#[test]
fn only_these_networks_reach_a_load_balancer() {
    on_a_node(
        "only_these_networks_reach_a_load_balancer",
        1,
        |net| async move {
            let (_api, client) = begin(&net, 1).await;
            let spec = |ranges: Value| {
                json!({
                    "type": "LoadBalancer", "clusterIP": "192.0.2.10",
                    "loadBalancerSourceRanges": ranges,
                    "ports": [{ "name": "http", "port": 80, "nodePort": 30080 }],
                })
            };
            let others = spec(json!(["192.0.2.0/24", "192.0.2.128/25"]));
            put_service(&client, "shop", "web", others).await;
            put_ingress(&client, "shop", "web", json!([{ "ip": "198.51.100.200" }])).await;
            endpoints(&client, "web", json!([pod(0)])).await;
            let _rules = Rules::start(client.clone(), config(&net)).await;
            let ask = || net.ask("outside", "198.51.100.200:80");
            assert_eq!(ask(), Err(ErrorKind::TimedOut));
            // This is about the address of the balancer only.
            assert!(net.ask("outside", "203.0.113.1:30080").is_ok());
            let ours = spec(json!(["203.0.113.0/30", "192.0.2.0/24"]));
            put_service(&client, "shop", "web", ours).await;
            soon(true, || ask().is_ok());
            // An address that the balancer answers for itself is left alone.
            let ingress = json!([{ "ip": "198.51.100.200", "ipMode": "Proxy" }]);
            put_ingress(&client, "shop", "web", ingress).await;
            soon(false, || {
                net.list(TABLE).unwrap().contains("198.51.100.200")
            });
        },
    );
}

#[test]
fn the_health_port_counts_endpoints_of_this_node() {
    on_a_node(
        "the_health_port_counts_endpoints_of_this_node",
        2,
        |net| async move {
            let (_api, client) = begin(&net, 2).await;
            let spec = json!({
                "type": "LoadBalancer", "clusterIP": "192.0.2.10",
                "externalTrafficPolicy": "Local", "healthCheckNodePort": 32000,
                "ports": [{ "name": "http", "port": 80, "nodePort": 30080 }],
            });
            put_service(&client, "shop", "web", spec).await;
            endpoints(&client, "web", json!([pod(0), pod(1), far()])).await;
            let rules = Rules::start(client.clone(), config(&net)).await;
            let (status, answer) = http(32000, "/healthz").await;
            assert_eq!(status, 200);
            assert!(answer.contains(r#""localEndpoints":2"#), "{answer}");
            assert!(
                answer.contains(r#"{"namespace":"shop","name":"web"}"#),
                "{answer}"
            );
            assert!(
                answer
                    .to_lowercase()
                    .contains("x-load-balancing-endpoint-weight: 2")
            );
            // From outside, where the balancer is.
            let said = net.http("outside", "203.0.113.1:32000").unwrap();
            assert!(said.contains("shop"), "{said}");

            let ending = json!({ "ready": false, "serving": true, "terminating": true });
            let last = json!([with(pod(0), "conditions", ending), far()]);
            endpoints(&client, "web", last).await;
            let start = Instant::now();
            while http(32000, "/").await.0 != 503 {
                assert!(start.elapsed() < patience());
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            delete::<Service>(&client, "shop", "web").await;
            while http(32000, "/").await.0 != 0 {
                assert!(start.elapsed() < 2 * patience());
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            rules.stop().await;
        },
    );
}

#[test]
fn open_connections_go_on_while_rules_change() {
    on_a_node(
        "open_connections_go_on_while_rules_change",
        3,
        |net| async move {
            let (_api, client) = begin(&net, 3).await;
            let spec = json!({ "clusterIP": "192.0.2.10", "ports": http_port() });
            put_service(&client, "shop", "web", spec).await;
            endpoints(&client, "web", json!([pod(0)])).await;
            let rules = Rules::start(client.clone(), config(&net)).await;
            let open = net.connect("outside", "192.0.2.10:80");
            assert!(talk(&open).unwrap().starts_with("pod0"));

            // New connections all the time; none fails while endpoints come and
            // go and the program itself ends and starts.
            let stop = Arc::new(AtomicBool::new(false));
            let stopped = Arc::clone(&stop);
            let others = net.inside("pod2", move || {
                let (mut count, mut failures) = (0, Vec::new());
                while !stopped.load(Ordering::Relaxed) {
                    let to = "192.0.2.10:80".parse().unwrap();
                    let stream = std::net::TcpStream::connect_timeout(&to, WAIT);
                    match stream.map(|s| talk(&s)) {
                        Ok(Ok(_)) => count += 1,
                        other => failures.push(format!("{other:?}")),
                    }
                    std::thread::sleep(Duration::from_millis(2));
                }
                (count, failures)
            });
            for round in 0..10 {
                let now = if round % 2 == 0 {
                    json!([pod(1), pod(2)])
                } else {
                    json!([pod(0), pod(1)])
                };
                endpoints(&client, "web", now).await;
                tokio::time::sleep(Duration::from_millis(60)).await;
            }
            rules.kill().await;
            let rules = Rules::start(client.clone(), config(&net)).await;
            endpoints(&client, "web", json!([pod(1)])).await;
            soon(named(&["pod1"]), || net.who("outside", "192.0.2.10:80", 8));
            stop.store(true, Ordering::Relaxed);
            let (count, failures) = others.join().unwrap();
            assert!(failures.is_empty(), "{failures:?}");
            assert!(count > 20, "{count}");
            // The first one is still where it was.
            assert!(talk(&open).unwrap().starts_with("pod0"));
            rules.stop().await;
            assert!(talk(&open).unwrap().starts_with("pod0"));
        },
    );
}

/// The rules of a service that the program has made, one after the other in
/// quick turns, with many new connections: each of them ends at an endpoint.
/// The kernel remembers where it led the first packet of a connection, so one
/// that goes wrong there is lost.
#[test]
fn no_new_connection_is_lost_in_thousands_of_changes() {
    on_a_node(
        "no_new_connection_is_lost_in_thousands_of_changes",
        3,
        |net| async move {
            const CHAIN: &str = "inet cave_services all4/shop/web/tcp/80";
            let (_api, client) = begin(&net, 3).await;
            // Each with an address of its own: the client has some 28,000 ports for
            // one, and none of them comes back in this time.
            const MOST: usize = 1500;
            for (affinity, ip) in [("None", "192.0.2.10"), ("ClientIP", "192.0.2.11")] {
                let spec = json!({
                    "clusterIP": ip, "ports": http_port(), "sessionAffinity": affinity,
                });
                put_service(&client, "shop", "web", spec).await;
                endpoints(&client, "web", json!([pod(0), pod(1)])).await;
                let rules = Rules::start(client.clone(), config(&net)).await;
                let listed = net.list(&format!("chain {CHAIN}")).unwrap();
                rules.stop().await;
                let line = |l: &str| l.trim().starts_with("meta") || l.trim().contains("goto");
                let own = listed.lines().filter(|l| line(l));
                let own = own.map(|l| format!("; add rule {CHAIN} {}", l.trim()));
                // Whoever is in the set of an endpoint does not come to the map.
                let sets = listed.split('@').skip(1).flat_map(|l| l.split(' ').next());
                let sets = sets.map(|set| format!("; flush set inet cave_services {set}"));
                // The same rules again are new ones for the kernel.
                let change = own.chain(sets).collect::<String>();
                let change = format!("flush chain {CHAIN}{change}\n");
                assert!(change.contains("numgen random mod 2"), "{listed}");
                assert_eq!(change.contains("flush set"), affinity == "ClientIP");

                let stop = Arc::new(AtomicBool::new(false));
                let mut clients = Vec::new();
                for _ in 0..12 {
                    let stopped = Arc::clone(&stop);
                    clients.push(net.inside("outside", move || {
                        let (mut count, mut lost) = (0, Vec::new());
                        while count + lost.len() < MOST && !stopped.load(Ordering::Relaxed) {
                            let to = format!("{ip}:80").parse().unwrap();
                            match std::net::TcpStream::connect_timeout(&to, WAIT) {
                                Ok(stream) => {
                                    talk(&stream).unwrap();
                                    count += 1;
                                }
                                Err(error) => lost.push(error.kind()),
                            }
                            std::thread::sleep(Duration::from_millis(2));
                        }
                        (count, lost)
                    }));
                }
                let changes = net.inside("node", move || quickly(&change, 4 * SECOND));
                let changes = changes.join().unwrap();
                stop.store(true, Ordering::Relaxed);
                let each: Vec<(usize, Vec<ErrorKind>)> =
                    clients.into_iter().map(|c| c.join().unwrap()).collect();
                let count: usize = each.iter().map(|(count, _)| count).sum();
                let lost: Vec<&ErrorKind> = each.iter().flat_map(|(_, lost)| lost).collect();
                assert!(count > 100 && changes > 100, "{count} in {changes} changes");
                assert!(
                    lost.is_empty(),
                    "{affinity}: {lost:?} of {count} in {changes} changes"
                );
            }
        },
    );
}

/// Gives `change` to `nft` again and again for as long as `time`, and says how
/// often.
fn quickly(change: &str, time: Duration) -> usize {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let mut nft = Command::new("nft");
    let nft = nft.arg("-i").stdin(Stdio::piped()).stdout(Stdio::null());
    let mut nft = nft.spawn().unwrap();
    let mut to = nft.stdin.take().unwrap();
    let begin = Instant::now();
    let mut changes = 0;
    while begin.elapsed() < time {
        to.write_all(change.as_bytes()).unwrap();
        changes += 1;
    }
    drop(to);
    assert!(nft.wait().unwrap().success());
    changes
}

#[test]
fn it_ends_and_starts_again_and_cleans_up() {
    on_a_node(
        "it_ends_and_starts_again_and_cleans_up",
        2,
        |net| async move {
            // Tables of others: of a firewall, and what Docker makes.
            let others = "
            table inet firewall {
                chain input { type filter hook input priority filter; policy accept;
                    tcp dport 9999 drop
                }
            }
            table ip nat {
                chain DOCKER { }
                chain PREROUTING { type nat hook prerouting priority dstnat; policy accept;
                    fib daddr type local jump DOCKER
                }
            }";
            net.nft(others).unwrap();
            let theirs = || {
                let tables = ["inet firewall", "ip nat", "inet cave0_pods"];
                tables.map(|t| net.list(&format!("table {t}")).unwrap())
            };
            let before = theirs();

            let (_api, client) = begin(&net, 2).await;
            for (name, ip) in [("web", "192.0.2.10"), ("old", "192.0.2.11")] {
                let spec = json!({ "clusterIP": ip, "ports": http_port() });
                put_service(&client, "shop", name, spec).await;
                endpoints(&client, name, json!([pod(0)])).await;
            }
            let rules = Rules::start(client.clone(), config(&net)).await;
            let loaded = net.list(TABLE).unwrap();
            // A second one on the same node does not get in between.
            let mut second = config(&net);
            second.http_listen = None;
            second.program_timeout = Duration::from_millis(300);
            let error = service_rules::run(client.clone(), second, std::future::pending()).await;
            assert!(
                matches!(error, Err(ServiceRulesError::Locked { .. })),
                "{error:?}"
            );

            // While it waits for the first one it can be told to stop.
            let mut second = config(&net);
            second.http_listen = None;
            let brief = tokio::time::sleep(Duration::from_millis(100));
            let waited = service_rules::run(client.clone(), second, brief);
            let waited = tokio::time::timeout(5 * SECOND, waited).await;
            assert!(waited.expect("it stops").is_ok());

            // Another user of the node cannot take the lock.
            use std::os::unix::fs::PermissionsExt;
            let lock = std::fs::metadata(config(&net).lock_file).unwrap();
            assert_eq!(lock.permissions().mode() & 0o777, 0o600);

            // The rules stay when it stops, and nobody notices.
            rules.stop().await;
            assert_eq!(net.list(TABLE).unwrap(), loaded);
            assert_eq!(net.who("pod1", "192.0.2.10:80", 2), named(&["pod0"]));
            // What went meanwhile is gone after the start.
            delete::<Service>(&client, "shop", "old").await;
            let rules = Rules::start(client.clone(), config(&net)).await;
            assert_eq!(net.ask("pod1", "192.0.2.10:80").unwrap(), "pod0 10.77.0.1");
            assert!(!net.list(TABLE).unwrap().contains("192.0.2.11"));
            assert_eq!(theirs(), before);
            // A port that the pod network leads to a pod.
            let mapped = net.ask("outside", "203.0.113.1:8888").unwrap();
            assert_eq!(mapped, "pod0 203.0.113.2");

            rules.kill().await;
            service_rules::clean_up(&config(&net)).await.unwrap();
            assert!(net.list(TABLE).is_err());
            assert_eq!(theirs(), before);
            // There is nothing left to clean up, and that is fine.
            service_rules::clean_up(&config(&net)).await.unwrap();

            let mut last = config(&net);
            last.remove_at_stop = true;
            let rules = Rules::start(client, last).await;
            assert!(net.list(TABLE).is_ok());
            rules.stop().await;
            assert!(net.list(TABLE).is_err());
            assert_eq!(theirs(), before);
            let _ = std::fs::remove_file(config(&net).lock_file);
        },
    );
}

#[test]
fn rules_that_somebody_removed_come_back() {
    on_a_node(
        "rules_that_somebody_removed_come_back",
        1,
        |net| async move {
            let (_api, client) = begin(&net, 1).await;
            let spec = json!({ "clusterIP": "192.0.2.10", "ports": http_port() });
            put_service(&client, "shop", "web", spec).await;
            endpoints(&client, "web", json!([pod(0)])).await;
            let mut config = config(&net);
            config.check_every = Duration::from_millis(100);
            // So many that a list of them takes several lines.
            for i in 0..40 {
                let range = format!("10.99.{}.0/24", 2 * i);
                config.pod_ranges.push(range.parse().unwrap());
            }
            let _rules = Rules::start(client.clone(), config).await;
            // As long as nobody touches the table it is the same one.
            let handle = || net.exec("node", &["nft", "-a", "list", "tables"], "");
            let before = handle();
            tokio::time::sleep(patience()).await;
            assert_eq!(handle(), before);
            for damage in ["flush ruleset", "flush chain inet cave_services nat_output"] {
                net.nft(damage).unwrap();
                soon(named(&["pod0"]), || net.who("node", "192.0.2.10:80", 1));
            }
            // Also when the next change comes before the next look.
            net.nft("flush ruleset").unwrap();
            let spec = json!({ "clusterIP": "192.0.2.11", "ports": http_port() });
            put_service(&client, "shop", "new", spec).await;
            endpoints(&client, "new", json!([pod(0)])).await;
            for to in ["192.0.2.10:80", "192.0.2.11:80"] {
                soon(named(&["pod0"]), || net.who("node", to, 1));
            }
        },
    );
}

/// News that change no rule do not put off the look at the rules.
#[test]
fn rules_come_back_while_there_is_other_news() {
    let test = "rules_come_back_while_there_is_other_news";
    on_a_node(test, 1, |net| async move {
        let (_api, client) = begin(&net, 1).await;
        let nodes: Api<Node> = Api::all(client.clone());
        let mut node: Node =
            serde_json::from_value(json!({ "metadata": { "name": "node-a" } })).unwrap();
        let params = PostParams::default();
        nodes.create(&params, &node).await.unwrap();
        let spec = json!({ "clusterIP": "192.0.2.10", "ports": http_port() });
        put_service(&client, "shop", "web", spec).await;
        endpoints(&client, "web", json!([pod(0)])).await;
        let mut config = config(&net);
        config.check_every = Duration::from_millis(400);
        let _rules = Rules::start(client, config).await;
        let news = tokio::spawn(async move {
            for i in 0.. {
                let beat = json!({ "example.com/beat": i.to_string() });
                node.metadata.annotations = serde_json::from_value(beat).unwrap();
                nodes.replace("node-a", &params, &node).await.unwrap();
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        });
        net.nft("delete table inet cave_services").unwrap();
        soon(true, || net.list(TABLE).is_ok());
        assert!(!news.is_finished());
        news.abort();
    });
}

/// Clients that open connections and say nothing do not keep others away.
#[test]
fn the_health_port_has_room_for_everybody() {
    let test = "the_health_port_has_room_for_everybody";
    on_a_node(test, 1, |net| async move {
        let (_api, client) = begin(&net, 1).await;
        let spec = json!({
            "type": "LoadBalancer", "clusterIP": "192.0.2.10",
            "externalTrafficPolicy": "Local", "healthCheckNodePort": 32000,
            "ports": [{ "name": "http", "port": 80, "nodePort": 30080 }],
        });
        put_service(&client, "shop", "web", spec).await;
        endpoints(&client, "web", json!([pod(0)])).await;
        let _rules = Rules::start(client, config(&net)).await;
        let mut held: Vec<_> = (0..100)
            .map(|_| net.connect("outside", "203.0.113.1:32000"))
            .collect();
        assert_eq!(http(32000, "/").await.0, 200);
        // They end by themselves, and then there is room for this one, too.
        use std::io::Read;
        for stream in &mut held {
            stream.set_read_timeout(Some(10 * SECOND)).unwrap();
            assert!(matches!(stream.read(&mut [0; 1]), Ok(0) | Err(_)));
        }
        assert!(net.http("outside", "203.0.113.1:32000").is_ok());
    });
}

/// A client that goes on sending datagrams from the same port.
#[test]
fn datagrams_are_led_to_the_new_endpoint() {
    let test = "datagrams_are_led_to_the_new_endpoint";
    if let Err(why) = run("conntrack", &["--version"], "") {
        return println!("LEFT OUT {test}: {why}");
    }
    on_a_node(test, 3, |net| async move {
        let (_api, client) = begin(&net, 3).await;
        let service = json!({
            "type": "NodePort", "clusterIP": "192.0.2.10",
            "ports": [{ "name": "talk", "port": 53, "protocol": "UDP", "nodePort": 30053 }],
        });
        let put = async |i: usize| {
            let ports = json!([{ "name": "talk", "port": 80, "protocol": "UDP" }]);
            put_slice(&client, "shop", "dns", "a", "IPv4", ports, json!([pod(i)])).await;
        };
        put_namespace(&client, "shop").await;
        let _rules = Rules::start(client.clone(), config(&net)).await;
        let socket = |from: &str, to: &'static str| {
            let work = move || {
                let socket = UdpSocket::bind("0.0.0.0:0").unwrap();
                socket.connect(to).unwrap();
                socket
            };
            net.inside(from, work).join().unwrap()
        };
        let sockets = [
            socket("pod2", "192.0.2.10:53"),
            socket("node", "192.0.2.10:53"),
            socket("outside", "203.0.113.1:30053"),
        ];
        // They ask before there is a service.
        for socket in &sockets {
            let _ = socket.send(b"who");
        }
        put_service(&client, "shop", "dns", service).await;
        for i in [0, 1, 0] {
            put(i).await;
            tokio::time::sleep(patience()).await;
            for (from, socket) in ["pod2", "node", "outside"].iter().zip(&sockets) {
                // An error of an earlier datagram can come first.
                let answer = talk_udp(socket).or_else(|_| talk_udp(socket));
                let flows = net.exec("node", &["conntrack", "-L", "-p", "udp"], "");
                let good = answer
                    .as_ref()
                    .is_ok_and(|a| a.starts_with(&format!("pod{i} ")));
                assert!(good, "{from} to pod{i}: {answer:?}\n{}", flows.unwrap());
            }
        }
        // An endpoint that is ready no more and works goes on with those it
        // has.
        let ending = json!({ "ready": false, "serving": true, "terminating": true });
        let ports = json!([{ "name": "talk", "port": 80, "protocol": "UDP" }]);
        let now = json!([with(pod(0), "conditions", ending), pod(1)]);
        put_slice(&client, "shop", "dns", "a", "IPv4", ports, now).await;
        tokio::time::sleep(patience()).await;
        assert!(talk_udp(&sockets[0]).unwrap().starts_with("pod0 "));
        assert!(
            net.ask_udp("pod2", "192.0.2.10:53")
                .unwrap()
                .starts_with("pod1 ")
        );
    });
}

#[test]
fn a_thousand_services() {
    on_a_node("a_thousand_services", 2, |net| async move {
        let (_api, client) = begin(&net, 2).await;
        let ip = |i: usize| format!("10.96.{}.{}", i / 250, i % 250 + 1);
        let puts = (0..1000).map(|i| {
            let client = client.clone();
            async move {
                let port = json!([{ "name": "http", "port": 80, "nodePort": 30000 + i }]);
                let spec = json!({ "type": "NodePort", "clusterIP": ip(i), "ports": port });
                let name = format!("s{i}");
                put_service(&client, "shop", &name, spec).await;
                endpoints(&client, &name, json!([pod(0), pod(1), far()])).await;
            }
        });
        use futures::StreamExt;
        let puts = futures::stream::iter(puts).buffer_unordered(16);
        puts.collect::<Vec<_>>().await;
        let start = Instant::now();
        let rules = Rules::start(client.clone(), config(&net)).await;
        let took = start.elapsed();
        assert!(took < 10 * SECOND, "{took:?} for the start");
        for i in [0, 500, 999] {
            let all = named(&["far", "pod0", "pod1"]);
            assert_eq!(net.who("pod0", &format!("{}:80", ip(i)), 40), all);
            let to = format!("203.0.113.1:{}", 30000 + i);
            assert_eq!(net.who("outside", &to, 40), all);
        }
        // One change among them.
        endpoints(&client, "s500", json!([pod(1)])).await;
        let to = format!("{}:80", ip(500));
        soon(named(&["pod1"]), || net.who("node", &to, 8));
        rules.kill().await;
        let _rules = Rules::start(client, config(&net)).await;
        assert_eq!(net.who("node", &to, 8), named(&["pod1"]));
    });
}

/// One datagram of SCTP without a socket for it, as not every kernel has
/// them: the start of an association arrives at the port of the pod.
#[test]
fn sctp() {
    use rustix::net::{AddressFamily, RecvFlags, SendFlags, SocketType, ipproto};
    on_a_node("sctp", 2, |net| async move {
        let (_api, client) = begin(&net, 2).await;
        let port = |port: u16| json!([{ "name": "s", "port": port, "protocol": "SCTP" }]);
        let spec = json!({ "clusterIP": "192.0.2.10", "ports": port(3868) });
        put_service(&client, "shop", "calls", spec).await;
        put_slice(
            &client,
            "shop",
            "calls",
            "a",
            "IPv4",
            port(5000),
            json!([pod(0)]),
        )
        .await;
        let _rules = Rules::start(client, config(&net)).await;
        let raw = || {
            let kind = SocketType::RAW;
            rustix::net::socket(AddressFamily::INET, kind, Some(ipproto::SCTP)).unwrap()
        };
        let receiver = net.inside("pod0", raw).join().unwrap();
        rustix::net::sockopt::set_socket_timeout(
            &receiver,
            rustix::net::sockopt::Timeout::Recv,
            Some(WAIT),
        )
        .unwrap();
        let send = move || {
            let mut packet = Vec::new();
            for number in [40000u16, 3868] {
                packet.extend_from_slice(&number.to_be_bytes());
            }
            packet.extend_from_slice(&[0; 8]);
            // INIT: tag, window, streams, first number.
            packet.extend_from_slice(&[1, 0, 0, 20, 0, 0, 0, 7, 0, 1, 0, 0]);
            packet.extend_from_slice(&[0, 1, 0, 1, 0, 0, 0, 9]);
            let sum = crc32c(&packet).to_le_bytes();
            packet[8..12].copy_from_slice(&sum);
            let to: std::net::SocketAddrV4 = "192.0.2.10:0".parse().unwrap();
            rustix::net::sendto(raw(), &packet, SendFlags::empty(), &to).unwrap();
        };
        net.inside("pod1", send).join().unwrap();
        let mut buffer = [0u8; 200];
        let (size, _) = rustix::net::recv(&receiver, &mut buffer, RecvFlags::empty()).unwrap();
        // After the header of IP: the ports.
        assert_eq!(size, 52);
        assert_eq!(u16::from_be_bytes([buffer[22], buffer[23]]), 5000);
    });
}

fn crc32c(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(!0u32, |sum, byte| {
        (0..8).fold(sum ^ u32::from(*byte), |sum, _| {
            sum >> 1 ^ (0x82f6_3b78 * (sum & 1))
        })
    })
}

#[test]
fn ipv6() {
    if !std::path::Path::new("/proc/sys/net/ipv6").exists() {
        return println!("LEFT OUT ipv6: the kernel of this machine has it switched off");
    }
    on_a_node("ipv6", 3, |net| async move {
        let (_api, client) = begin(&net, 3).await;
        let spec = json!({
            "type": "NodePort",
            "clusterIP": "192.0.2.10", "clusterIPs": ["192.0.2.10", "2001:db8:1::10"],
            "externalIPs": ["2001:db8:1::e"],
            "sessionAffinity": "None",
            "ports": [
                { "name": "http", "port": 80, "nodePort": 30080 },
                { "name": "talk", "port": 53, "protocol": "UDP", "nodePort": 30053 },
            ],
        });
        put_service(&client, "shop", "web", spec).await;
        let spec = json!({
            "clusterIP": "2001:db8:1::11", "clusterIPs": ["2001:db8:1::11"],
            "ports": http_port(),
        });
        put_service(&client, "shop", "empty", spec).await;
        let ports = json!([
            { "name": "http", "port": 80 },
            { "name": "talk", "port": 80, "protocol": "UDP" },
        ]);
        let six =
            |i: usize| json!({ "addresses": [format!("fd77::{}", 11 + i)], "nodeName": "node-a" });
        put_slice(
            &client,
            "shop",
            "web",
            "four",
            "IPv4",
            ports.clone(),
            json!([pod(2)]),
        )
        .await;
        put_slice(
            &client,
            "shop",
            "web",
            "six",
            "IPv6",
            ports,
            json!([six(0), six(1)]),
        )
        .await;
        let _rules = Rules::start(client, config(&net)).await;
        let both = named(&["pod0", "pod1"]);
        for (from, to) in [
            ("pod2", "[2001:db8:1::10]:80"),
            ("pod0", "[2001:db8:1::10]:80"),
            ("node", "[2001:db8:1::10]:80"),
            ("outside", "[2001:db8:3::1]:30080"),
            ("outside", "[2001:db8:1::e]:80"),
        ] {
            assert_eq!(net.who(from, to, 25), both, "{from} to {to}");
        }
        assert_eq!(net.who("node", "192.0.2.10:80", 5), named(&["pod2"]));
        assert!(net.ask_udp("pod2", "[2001:db8:1::10]:53").is_ok());
        for from in ["node", "pod2"] {
            let answer = net.ask(from, "[2001:db8:1::11]:80");
            assert_eq!(answer, Err(ErrorKind::ConnectionRefused), "{from}");
        }
    });
}

/// `wget http://web` in a pod, with the names of `cave-dns` behind a service
/// of their own.
#[test]
fn a_pod_reaches_a_service_by_its_name() {
    let test = "a_pod_reaches_a_service_by_its_name";
    if let Err(why) = run("wget", &["--version"], "") {
        return println!("LEFT OUT {test}: {why}");
    }
    on_a_node(test, 3, |net| async move {
        let (_api, client) = begin(&net, 3).await;
        put_namespace(&client, "kube-system").await;
        let spec = json!({ "clusterIP": "192.0.2.10", "ports": http_port() });
        put_service(&client, "shop", "web", spec).await;
        endpoints(&client, "web", json!([pod(0), pod(1)])).await;
        let ports = json!([
            { "name": "dns", "port": 53, "protocol": "UDP" },
            { "name": "dns-tcp", "port": 53 },
        ]);
        let spec = json!({ "clusterIP": "192.0.2.53", "ports": ports });
        put_service(&client, "kube-system", "kube-dns", spec).await;
        let gateway = json!([{ "addresses": ["10.77.0.1"], "nodeName": "node-a" }]);
        put_slice(
            &client,
            "kube-system",
            "kube-dns",
            "a",
            "IPv4",
            ports,
            gateway,
        )
        .await;

        use cave_dns::cluster::{ClusterDnsConfig, Upstream};
        let mut names = ClusterDnsConfig::new(vec!["10.77.0.1:53".parse().unwrap()]);
        names.upstream = Upstream::None;
        let names = cave_dns::cluster::run(client.clone(), names, std::future::pending());
        let names = tokio::spawn(names);
        let _rules = Rules::start(client, config(&net)).await;

        let folder = format!("/etc/netns/{}", net.name("pod2"));
        std::fs::create_dir_all(&folder).unwrap();
        let text = "nameserver 192.0.2.53\n\
                    search shop.svc.cluster.local svc.cluster.local cluster.local\n\
                    options ndots:5\n";
        std::fs::write(format!("{folder}/resolv.conf"), text).unwrap();
        for name in ["web", "web.shop", "web.shop.svc.cluster.local"] {
            let url = format!("http://{name}/");
            // Without the proxy of the machine, if it has one.
            let wget = ["wget", "-qO-", "-T", "3", "-t", "1", "--no-proxy", &url];
            soon(true, || {
                net.exec("pod2", &wget, "")
                    .is_ok_and(|said| said.starts_with("pod"))
            });
        }
        // From outside, by the port of the node.
        assert!(!names.is_finished());
    });
}

/// With the apiserver of Kubernetes, and with no other rights than those the
/// program says it needs.
#[test]
fn with_the_apiserver_of_kubernetes() {
    let test = "with_the_apiserver_of_kubernetes";
    on_a_node(test, 2, move |net| async move {
        let mut api = match RealApi::start("rules").await {
            Ok(api) => api,
            Err(why) => return println!("LEFT OUT {test}: {why}"),
        };
        for i in 0..2 {
            net.serve(&format!("pod{i}"), 80, &format!("pod{i}"));
        }
        let admin = api.client();
        put_namespace(&admin, "shop").await;
        let spec = json!({
            "type": "LoadBalancer", "externalTrafficPolicy": "Local",
            "ports": [{ "name": "http", "port": 80, "targetPort": "http" }],
        });
        let web = put_service(&admin, "shop", "web", spec).await.spec.unwrap();
        put_ingress(&admin, "shop", "web", json!([{ "ip": "198.51.100.200" }])).await;
        endpoints(&admin, "web", json!([pod(0)])).await;
        // Without an address it is not for this program.
        let headless = json!({ "clusterIP": "None", "ports": http_port() });
        put_service(&admin, "shop", "headless", headless).await;
        let client = api.client_with(rights()).await;
        let _rules = Rules::start(client, config(&net)).await;
        let cluster = format!("{}:80", web.cluster_ip.unwrap());
        let node_port = web.ports.unwrap()[0].node_port.unwrap();
        for (from, to) in [
            ("pod1", cluster.clone()),
            ("outside", "198.51.100.200:80".into()),
            ("outside", format!("203.0.113.1:{node_port}")),
        ] {
            assert_eq!(net.who(from, &to, 3), named(&["pod0"]));
        }
        let health = web.health_check_node_port.unwrap();
        assert_eq!(http(health as u16, "/").await.0, 200);
        endpoints(&admin, "web", json!([pod(1)])).await;
        soon(named(&["pod1"]), || net.who("node", &cluster, 5));

        api.go_away();
        tokio::time::sleep(patience()).await;
        assert_eq!(net.who("node", &cluster, 5), named(&["pod1"]));
        api.come_back().await.unwrap();
        delete::<EndpointSlice>(&admin, "shop", "web-a").await;
        let start = Instant::now();
        while net.ask("node", &cluster) != Err(ErrorKind::ConnectionRefused) {
            assert!(start.elapsed() < 10 * SECOND);
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });
}
