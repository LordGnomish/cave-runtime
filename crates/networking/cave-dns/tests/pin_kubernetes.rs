// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Kubernetes plugin: what `KubernetesPlugin` asks an API server for, how the
//! Services and Endpoints it gets back become DNS answers, and what a failed
//! synchronisation leaves behind.
//!
//! The plugin builds its client from the process environment (`KUBECONFIG`),
//! so every case points that variable at a kubeconfig for a canned HTTP
//! server on the loopback interface; no cluster is involved. `ready` returns
//! `Ok(())` whatever the API server says: the text of a failed
//! synchronisation only reaches the log, so the log line is what is pinned.
//!
//! Every case installs the `ring` provider of rustls for the process first;
//! `pin_kubernetes_provider.rs` pins what happens without one.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use cave_dns::config::{KubernetesConfig, PodMode};
use cave_dns::error::DnsResult;
use cave_dns::plugins::kubernetes::KubernetesPlugin;
use cave_dns::plugins::{Next, Plugin, PluginChain, Protocol, QueryContext};
use cave_dns::protocol::message::make_query;
use hickory_proto::rr::RecordType;
use serde_json::{Value, json};
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Metadata, Subscriber};

// ── a canned API server ──────────────────────────────────────────────────────

/// The answers of one API server: request path, status, body.
type Routes = Vec<(&'static str, u16, String)>;

/// An HTTP/1.1 server on the loopback interface that answers each request
/// from `Routes` (404 for any other path) and keeps the request lines. It can
/// be given answers for its first requests, whatever their path.
struct FakeApi {
    url: String,
    seen: Arc<Mutex<Vec<String>>>,
}

impl FakeApi {
    fn start(routes: Routes) -> Self {
        Self::start_after(Vec::new(), routes)
    }

    /// Answers the first requests with `first`, in order, then from `routes`.
    fn start_after(first: Vec<(u16, String)>, routes: Routes) -> Self {
        let mut first = first.into_iter();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                serve(stream, &mut first, &routes, &log);
            }
        });
        Self { url, seen }
    }

    /// `METHOD target` of every request so far, in order of arrival.
    fn requests(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }
}

fn serve(
    mut stream: TcpStream,
    first: &mut impl Iterator<Item = (u16, String)>,
    routes: &Routes,
    seen: &Mutex<Vec<String>>,
) {
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
    let mut head = Vec::new();
    let mut buf = [0u8; 1024];
    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
        match stream.read(&mut buf) {
            Ok(0) | Err(_) => return,
            Ok(n) => head.extend_from_slice(&buf[..n]),
        }
    }
    let head = String::from_utf8_lossy(&head);
    let mut request_line = head.lines().next().unwrap_or_default().split(' ');
    let method = request_line.next().unwrap_or_default();
    let target = request_line.next().unwrap_or_default();
    seen.lock().unwrap().push(format!("{method} {target}"));

    let path = target.split('?').next().unwrap_or_default();
    let (status, body) = first.next().unwrap_or_else(|| {
        routes
            .iter()
            .find(|(route, _, _)| *route == path)
            .map(|(_, status, body)| (*status, body.clone()))
            .unwrap_or_else(|| {
                let message = "the server could not find the requested resource";
                (404, status_body(404, "NotFound", message))
            })
    });
    let response = format!(
        "HTTP/1.1 {status} Canned\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes()).ok();
}

/// A `Status` object as the API server sends it with an error code.
fn status_body(code: u16, reason: &str, message: &str) -> String {
    json!({
        "kind": "Status",
        "apiVersion": "v1",
        "metadata": {},
        "status": "Failure",
        "message": message,
        "reason": reason,
        "code": code,
    })
    .to_string()
}

fn service_list(items: Vec<Value>) -> String {
    json!({
        "kind": "ServiceList",
        "apiVersion": "v1",
        "metadata": { "resourceVersion": "1001" },
        "items": items,
    })
    .to_string()
}

fn service(metadata: Value, spec: Value) -> Value {
    json!({ "metadata": metadata, "spec": spec, "status": { "loadBalancer": {} } })
}

fn cluster_ip_service(name: &str, cluster_ip: &str) -> Value {
    service(
        json!({ "name": name, "resourceVersion": "900" }),
        json!({
            "type": "ClusterIP",
            "clusterIP": cluster_ip,
            "clusterIPs": [cluster_ip],
            "ports": [{ "port": 80, "protocol": "TCP", "targetPort": 8080 }],
        }),
    )
}

fn headless_service(name: &str) -> Value {
    service(
        json!({ "name": name, "resourceVersion": "900" }),
        json!({ "type": "ClusterIP", "clusterIP": "None", "clusterIPs": ["None"] }),
    )
}

/// The Services of the namespace `shop`, one of every kind the plugin tells
/// apart.
fn shop_services() -> String {
    service_list(vec![
        cluster_ip_service("web", "192.0.2.10"),
        cluster_ip_service("web6", "2001:db8::10"),
        service(
            json!({ "name": "dual", "resourceVersion": "900" }),
            json!({
                "type": "ClusterIP",
                "clusterIP": "192.0.2.50",
                "clusterIPs": ["192.0.2.50", "2001:db8::50"],
                "ipFamilies": ["IPv4", "IPv6"],
            }),
        ),
        service(
            json!({ "name": "mail", "resourceVersion": "900" }),
            json!({ "type": "ExternalName", "externalName": "mail.example.com" }),
        ),
        service(
            json!({ "name": "alias", "resourceVersion": "900" }),
            json!({
                "type": "ClusterIP",
                "clusterIP": "192.0.2.40",
                "externalName": "alias.example.com",
            }),
        ),
        headless_service("db"),
        headless_service("lonely"),
        cluster_ip_service("pending", ""),
        cluster_ip_service("odd", "not-an-address"),
        service(
            json!({ "resourceVersion": "900" }),
            json!({ "type": "ClusterIP", "clusterIP": "192.0.2.30" }),
        ),
    ])
}

/// The Endpoints of the headless Service `db`: two subsets, both address
/// families, one address that is not ready.
fn db_endpoints() -> String {
    json!({
        "kind": "Endpoints",
        "apiVersion": "v1",
        "metadata": { "name": "db", "namespace": "shop", "resourceVersion": "950" },
        "subsets": [
            {
                "addresses": [{ "ip": "192.0.2.21" }, { "ip": "192.0.2.22", "nodeName": "node-b" }],
                "notReadyAddresses": [{ "ip": "192.0.2.29" }],
                "ports": [{ "port": 5432, "protocol": "TCP" }],
            },
            {
                "addresses": [{ "ip": "2001:db8::21" }],
                "ports": [{ "port": 5432, "protocol": "TCP" }],
            },
        ],
    })
    .to_string()
}

fn shop_routes() -> Routes {
    vec![
        ("/api/v1/namespaces/shop/services", 200, shop_services()),
        ("/api/v1/namespaces/shop/endpoints/db", 200, db_endpoints()),
    ]
}

/// A kubeconfig whose only cluster is `server`, in the scratch directory cargo
/// gives integration tests.
fn kubeconfig(case: &str, server: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("pin_kubernetes");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{case}.yaml"));
    let text = format!(
        "apiVersion: v1\n\
         kind: Config\n\
         clusters:\n\
         - name: pin\n\
         \x20 cluster:\n\
         \x20   server: {server}\n\
         contexts:\n\
         - name: pin\n\
         \x20 context:\n\
         \x20   cluster: pin\n\
         \x20   user: pin\n\
         users:\n\
         - name: pin\n\
         \x20 user: {{}}\n\
         current-context: pin\n"
    );
    std::fs::write(&path, text).unwrap();
    path
}

// ── the plugin's log lines ───────────────────────────────────────────────────

/// Keeps the events of this crate as `LEVEL message field=value`.
struct Capture(Arc<Mutex<Vec<String>>>);

impl Subscriber for Capture {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.target().starts_with("cave_dns")
    }

    fn new_span(&self, _: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }

    fn record(&self, _: &Id, _: &Record<'_>) {}

    fn record_follows_from(&self, _: &Id, _: &Id) {}

    fn event(&self, event: &Event<'_>) {
        let mut line = Line::default();
        event.record(&mut line);
        let level = event.metadata().level();
        self.0
            .lock()
            .unwrap()
            .push(format!("{level} {}{}", line.message, line.fields));
    }

    fn enter(&self, _: &Id) {}

    fn exit(&self, _: &Id) {}
}

#[derive(Default)]
struct Line {
    message: String,
    fields: String,
}

impl Visit for Line {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.message = format!("{value:?}");
        } else {
            self.fields
                .push_str(&format!(" {}={value:?}", field.name()));
        }
    }
}

// ── one synchronisation and the questions after it ───────────────────────────

/// Stands behind the Kubernetes plugin in the chain and counts the queries it
/// is handed.
#[derive(Default)]
struct PassedOn(AtomicUsize);

#[async_trait]
impl Plugin for PassedOn {
    fn name(&self) -> &str {
        "passed-on"
    }

    async fn handle<'a>(&'a self, _ctx: &mut QueryContext, _next: Next<'a>) -> DnsResult<()> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

/// What `ask` reports for a query the plugin did not answer.
const PASSED_ON: &str = "(passed on to the next plugin)";

/// The process environment is one per test binary; a synchronisation holds
/// this lock from the moment it sets the variables until the client has read
/// them.
static ENVIRONMENT: Mutex<()> = Mutex::new(());

struct Synced {
    chain: PluginChain,
    passed_on: Arc<PassedOn>,
    runtime: tokio::runtime::Runtime,
    /// What `ready` returned.
    ready: Result<(), String>,
    /// The log lines of the crate during `ready`.
    log: Vec<String>,
}

/// Runs `ready` on a chain of the Kubernetes plugin and `PassedOn`, with
/// `KUBECONFIG` set to `kubeconfig` and nothing else in the environment that
/// the client reads.
fn sync(kubeconfig: &Path, config: KubernetesConfig) -> Synced {
    // `ring` is the provider this crate asks rustls for in its manifest, and
    // the one the `cave-runtime` binary installs; rustls 0.23.48 marks it as
    // deprecated (no post-quantum key exchange).
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();

    let passed_on = Arc::new(PassedOn::default());
    let plugins: Vec<Arc<dyn Plugin>> = vec![
        Arc::new(KubernetesPlugin::new(config)),
        Arc::clone(&passed_on) as Arc<dyn Plugin>,
    ];
    let chain = PluginChain::new(plugins);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let lines = Arc::new(Mutex::new(Vec::new()));

    let ready = {
        let _environment = ENVIRONMENT.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: the environment is written only here, under `ENVIRONMENT`,
        // and the only code of this binary that reads it is the client set-up
        // inside `ready`, which runs below under the same lock.
        unsafe {
            std::env::set_var("KUBECONFIG", kubeconfig);
            for name in [
                "KUBERNETES_SERVICE_HOST",
                "KUBERNETES_SERVICE_PORT",
                "HTTP_PROXY",
                "http_proxy",
                "HTTPS_PROXY",
                "https_proxy",
            ] {
                std::env::remove_var(name);
            }
        }
        let _log = tracing::subscriber::set_default(Capture(Arc::clone(&lines)));
        runtime
            .block_on(chain.ready_all())
            .map_err(|e| e.to_string())
    };

    let log = lines.lock().unwrap().clone();
    Synced {
        chain,
        passed_on,
        runtime,
        ready,
        log,
    }
}

impl Synced {
    /// The answer section for one question, one record per line, or
    /// `PASSED_ON`.
    fn ask(&self, name: &str, rtype: RecordType) -> Vec<String> {
        let request = make_query(name, rtype).unwrap();
        let client = "192.0.2.77:5300".parse().unwrap();
        let mut ctx = QueryContext::new(request, client, Protocol::Udp);
        let before = self.passed_on.0.load(Ordering::SeqCst);
        self.runtime.block_on(self.chain.execute(&mut ctx)).unwrap();
        let mut lines: Vec<String> = ctx.response.answers.iter().map(|r| r.to_string()).collect();
        if self.passed_on.0.load(Ordering::SeqCst) != before {
            lines.push(PASSED_ON.to_string());
        }
        lines
    }
}

fn namespaces(names: &[&str]) -> KubernetesConfig {
    KubernetesConfig {
        namespaces: names.iter().map(|n| n.to_string()).collect(),
        ..KubernetesConfig::default()
    }
}

// ── Services and Endpoints → answers ─────────────────────────────────────────

#[test]
fn a_namespace_is_read_with_one_list_and_one_get_per_headless_service() {
    let api = FakeApi::start(shop_routes());
    let synced = sync(&kubeconfig("requests", &api.url), namespaces(&["shop"]));

    assert_eq!(synced.ready, Ok(()));
    assert_eq!(synced.log, ["INFO kubernetes plugin synced"]);
    assert_eq!(
        api.requests(),
        [
            "GET /api/v1/namespaces/shop/services?",
            "GET /api/v1/namespaces/shop/endpoints/db",
            "GET /api/v1/namespaces/shop/endpoints/lonely",
        ]
    );
}

#[test]
fn a_cluster_ip_becomes_an_address_record_of_its_family() {
    let api = FakeApi::start(shop_routes());
    let synced = sync(&kubeconfig("cluster-ip", &api.url), namespaces(&["shop"]));

    assert_eq!(
        synced.ask("web.shop.svc.cluster.local.", RecordType::A),
        ["web.shop.svc.cluster.local. 5 IN A 192.0.2.10"]
    );
    assert_eq!(
        synced.ask("web.shop.svc.cluster.local.", RecordType::AAAA),
        [PASSED_ON]
    );
    assert_eq!(
        synced.ask("web6.shop.svc.cluster.local.", RecordType::AAAA),
        ["web6.shop.svc.cluster.local. 5 IN AAAA 2001:db8::10"]
    );
    assert_eq!(
        synced.ask("web6.shop.svc.cluster.local.", RecordType::A),
        [PASSED_ON]
    );
    // Only `clusterIP` is read: the second family of a dual-stack Service
    // (`clusterIPs`) gets no record.
    assert_eq!(
        synced.ask("dual.shop.svc.cluster.local.", RecordType::A),
        ["dual.shop.svc.cluster.local. 5 IN A 192.0.2.50"]
    );
    assert_eq!(
        synced.ask("dual.shop.svc.cluster.local.", RecordType::AAAA),
        [PASSED_ON]
    );
    // A Service without a name is published as `unknown`.
    assert_eq!(
        synced.ask("unknown.shop.svc.cluster.local.", RecordType::A),
        ["unknown.shop.svc.cluster.local. 5 IN A 192.0.2.30"]
    );
}

#[test]
fn an_empty_or_unreadable_cluster_ip_and_an_unknown_name_are_passed_on() {
    let api = FakeApi::start(shop_routes());
    let synced = sync(&kubeconfig("refused", &api.url), namespaces(&["shop"]));

    for name in [
        "pending.shop.svc.cluster.local.",
        "odd.shop.svc.cluster.local.",
        "absent.shop.svc.cluster.local.",
        "web.other.svc.cluster.local.",
        "web.shop.svc.example.org.",
        "web.shop.cluster.local.",
    ] {
        for rtype in [RecordType::A, RecordType::AAAA, RecordType::CNAME] {
            assert_eq!(synced.ask(name, rtype), [PASSED_ON], "{name} {rtype}");
        }
    }
}

#[test]
fn an_external_name_becomes_a_cname_only_for_the_type_external_name() {
    let api = FakeApi::start(shop_routes());
    let synced = sync(&kubeconfig("external", &api.url), namespaces(&["shop"]));

    assert_eq!(
        synced.ask("mail.shop.svc.cluster.local.", RecordType::CNAME),
        ["mail.shop.svc.cluster.local. 5 IN CNAME mail.example.com."]
    );
    // The CNAME is not followed and not returned for an address query.
    assert_eq!(
        synced.ask("mail.shop.svc.cluster.local.", RecordType::A),
        [PASSED_ON]
    );
    assert_eq!(
        synced.ask("alias.shop.svc.cluster.local.", RecordType::CNAME),
        [PASSED_ON]
    );
    assert_eq!(
        synced.ask("alias.shop.svc.cluster.local.", RecordType::A),
        ["alias.shop.svc.cluster.local. 5 IN A 192.0.2.40"]
    );
}

#[test]
fn a_headless_service_answers_with_the_ready_addresses_of_its_endpoints() {
    let api = FakeApi::start(shop_routes());
    let synced = sync(&kubeconfig("headless", &api.url), namespaces(&["shop"]));

    assert_eq!(
        synced.ask("db.shop.svc.cluster.local.", RecordType::A),
        [
            "db.shop.svc.cluster.local. 5 IN A 192.0.2.21",
            "db.shop.svc.cluster.local. 5 IN A 192.0.2.22",
        ]
    );
    assert_eq!(
        synced.ask("db.shop.svc.cluster.local.", RecordType::AAAA),
        ["db.shop.svc.cluster.local. 5 IN AAAA 2001:db8::21"]
    );
    // No Endpoints object (404): no records, and the synchronisation goes on.
    assert_eq!(
        synced.ask("lonely.shop.svc.cluster.local.", RecordType::A),
        [PASSED_ON]
    );
    assert_eq!(synced.log, ["INFO kubernetes plugin synced"]);
}

#[test]
fn without_namespaces_only_default_is_read() {
    let api = FakeApi::start(vec![(
        "/api/v1/namespaces/default/services",
        200,
        service_list(vec![cluster_ip_service("kubernetes", "192.0.2.1")]),
    )]);
    let synced = sync(
        &kubeconfig("default", &api.url),
        KubernetesConfig::default(),
    );

    assert_eq!(synced.ready, Ok(()));
    assert_eq!(api.requests(), ["GET /api/v1/namespaces/default/services?"]);
    assert_eq!(
        synced.ask("kubernetes.default.svc.cluster.local.", RecordType::A),
        ["kubernetes.default.svc.cluster.local. 5 IN A 192.0.2.1"]
    );
}

#[test]
fn every_zone_gets_every_namespace_and_the_configured_ttl() {
    let api = FakeApi::start(vec![
        (
            "/api/v1/namespaces/shop/services",
            200,
            service_list(vec![cluster_ip_service("web", "192.0.2.10")]),
        ),
        (
            "/api/v1/namespaces/tools/services",
            200,
            service_list(vec![cluster_ip_service("wiki", "192.0.2.60")]),
        ),
    ]);
    let config = KubernetesConfig {
        zones: vec!["cluster.local.".into(), "example.org.".into()],
        ttl: 30,
        ..namespaces(&["shop", "tools"])
    };
    let synced = sync(&kubeconfig("zones", &api.url), config);

    assert_eq!(
        api.requests(),
        [
            "GET /api/v1/namespaces/shop/services?",
            "GET /api/v1/namespaces/tools/services?",
            "GET /api/v1/namespaces/shop/services?",
            "GET /api/v1/namespaces/tools/services?",
        ]
    );
    assert_eq!(
        synced.ask("web.shop.svc.cluster.local.", RecordType::A),
        ["web.shop.svc.cluster.local. 30 IN A 192.0.2.10"]
    );
    assert_eq!(
        synced.ask("wiki.tools.svc.cluster.local.", RecordType::A),
        ["wiki.tools.svc.cluster.local. 30 IN A 192.0.2.60"]
    );
    assert_eq!(
        synced.ask("web.shop.svc.example.org.", RecordType::A),
        ["web.shop.svc.example.org. 30 IN A 192.0.2.10"]
    );
    assert_eq!(
        synced.ask("wiki.tools.svc.example.org.", RecordType::A),
        ["wiki.tools.svc.example.org. 30 IN A 192.0.2.60"]
    );
}

#[test]
fn the_endpoint_kubeconfig_pods_and_external_names_settings_change_nothing() {
    let api = FakeApi::start(shop_routes());
    let config = KubernetesConfig {
        endpoint: Some("https://192.0.2.200:6443".into()),
        kubeconfig: Some("/nonexistent/cave-dns-pin/kubeconfig".into()),
        pods: PodMode::Verified,
        external_names: false,
        cluster_domain: "example.org".into(),
        ..namespaces(&["shop"])
    };
    let synced = sync(&kubeconfig("settings", &api.url), config);

    assert_eq!(synced.log, ["INFO kubernetes plugin synced"]);
    assert_eq!(
        api.requests(),
        [
            "GET /api/v1/namespaces/shop/services?",
            "GET /api/v1/namespaces/shop/endpoints/db",
            "GET /api/v1/namespaces/shop/endpoints/lonely",
        ]
    );
    assert_eq!(
        synced.ask("web.shop.svc.cluster.local.", RecordType::A),
        ["web.shop.svc.cluster.local. 5 IN A 192.0.2.10"]
    );
    assert_eq!(
        synced.ask("mail.shop.svc.cluster.local.", RecordType::CNAME),
        ["mail.shop.svc.cluster.local. 5 IN CNAME mail.example.com."]
    );
}

// ── failed synchronisations ──────────────────────────────────────────────────

/// How every failed synchronisation starts in the log.
const FAILED: &str =
    "WARN kubernetes plugin: initial sync failed (continuing) error=Kubernetes error: ";

#[test]
fn a_refused_list_is_logged_and_leaves_nothing_to_answer() {
    let message = "services is forbidden: User \"system:serviceaccount:dns:cave-dns\" cannot list resource \"services\" in API group \"\" in the namespace \"vault\"";
    let mut routes = shop_routes();
    routes.push((
        "/api/v1/namespaces/vault/services",
        403,
        status_body(403, "Forbidden", message),
    ));
    let api = FakeApi::start(routes);
    let synced = sync(
        &kubeconfig("forbidden", &api.url),
        namespaces(&["shop", "vault"]),
    );

    assert_eq!(synced.ready, Ok(()));
    assert_eq!(
        synced.log,
        [format!(
            "{FAILED}list services in vault: ApiError: {message}: Forbidden (Status {{ status: Some(Failure), code: 403, message: {message:?}, metadata: Some(ListMeta {{ continue_: None, remaining_item_count: None, resource_version: None, self_link: None, shard_info: None }}), reason: \"Forbidden\", details: None }})"
        )]
    );
    // The namespace read before the refusal is not published either.
    assert_eq!(
        synced.ask("web.shop.svc.cluster.local.", RecordType::A),
        [PASSED_ON]
    );
}

#[test]
fn a_list_that_is_not_json_is_logged() {
    let api = FakeApi::start(vec![(
        "/api/v1/namespaces/shop/services",
        200,
        "<html>gateway</html>".to_string(),
    )]);
    let synced = sync(&kubeconfig("not-json", &api.url), namespaces(&["shop"]));

    assert_eq!(synced.ready, Ok(()));
    assert_eq!(
        synced.log,
        [format!(
            "{FAILED}list services in shop: Error deserializing response: expected value at line 1 column 1"
        )]
    );
}

#[test]
fn a_namespace_the_api_server_does_not_know_is_logged() {
    let api = FakeApi::start(Vec::new());
    let synced = sync(&kubeconfig("not-found", &api.url), namespaces(&["shop"]));

    assert_eq!(synced.ready, Ok(()));
    assert_eq!(
        synced.log,
        [format!(
            "{FAILED}list services in shop: ApiError: the server could not find the requested resource: NotFound (Status {{ status: Some(Failure), code: 404, message: \"the server could not find the requested resource\", metadata: Some(ListMeta {{ continue_: None, remaining_item_count: None, resource_version: None, self_link: None, shard_info: None }}), reason: \"NotFound\", details: None }})"
        )]
    );
}

#[test]
fn a_list_answered_with_503_twice_before_the_api_server_serves_it() {
    let message = "the server is currently unable to handle the request";
    let unavailable = status_body(503, "ServiceUnavailable", message);
    let api = FakeApi::start_after(
        vec![(503, unavailable.clone()), (503, unavailable)],
        shop_routes(),
    );
    let synced = sync(&kubeconfig("unavailable", &api.url), namespaces(&["shop"]));

    assert_eq!(synced.ready, Ok(()));
    // The client asks again after a 503 (as after a 429 or a 504), so the
    // synchronisation goes through on the third list.
    assert_eq!(
        api.requests(),
        [
            "GET /api/v1/namespaces/shop/services?",
            "GET /api/v1/namespaces/shop/services?",
            "GET /api/v1/namespaces/shop/services?",
            "GET /api/v1/namespaces/shop/endpoints/db",
            "GET /api/v1/namespaces/shop/endpoints/lonely",
        ]
    );
    assert_eq!(synced.log, ["INFO kubernetes plugin synced"]);
    assert_eq!(
        synced.ask("web.shop.svc.cluster.local.", RecordType::A),
        ["web.shop.svc.cluster.local. 5 IN A 192.0.2.10"]
    );
}

#[test]
fn an_api_server_that_is_not_there_is_logged() {
    // A port nothing listens on: bound, read, released.
    let closed = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let synced = sync(
        &kubeconfig("closed-port", &format!("http://{closed}")),
        namespaces(&["shop"]),
    );

    assert_eq!(synced.ready, Ok(()));
    assert_eq!(
        synced.log,
        [format!(
            "{FAILED}list services in shop: ServiceError: client error (Connect)"
        )]
    );
    assert_eq!(
        synced.ask("web.shop.svc.cluster.local.", RecordType::A),
        [PASSED_ON]
    );
}

#[test]
fn without_a_usable_configuration_the_failure_is_logged() {
    let synced = sync(
        Path::new("/nonexistent/cave-dns-pin/kubeconfig"),
        namespaces(&["shop"]),
    );

    assert_eq!(synced.ready, Ok(()));
    assert_eq!(
        synced.log,
        [format!(
            "{FAILED}cannot connect to kube API: Failed to infer configuration: failed to infer config: in-cluster: (failed to read an incluster environment variable: environment variable not found), kubeconfig: (failed to read kubeconfig from '\"/nonexistent/cave-dns-pin/kubeconfig\"': No such file or directory (os error 2))"
        )]
    );
    assert_eq!(
        synced.ask("web.shop.svc.cluster.local.", RecordType::A),
        [PASSED_ON]
    );
}
