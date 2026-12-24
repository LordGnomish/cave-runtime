// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors

use super::process::linux::{Stat, limit};
use super::*;
use crate::cluster::init;
use crate::cluster_runtime::ClusterRuntime;
use crate::front_door::{self, Allowed, Settings};
use crate::parts::Board;
use crate::sign_in::SignIn;
use axum::body::{Body, to_bytes};
use axum::extract::Request;
use axum::routing::post;
use cave_auth::jwt_middleware::JwtClaims;
use cave_auth::people::People;
use cave_auth::signing_key::{SigningKey, in_folder};
use cave_metrics::promql::ast::Expr;
use cave_metrics::promql::parse;
use chrono::Utc;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tempfile::TempDir;
use tower::ServiceExt;

// ── A server ────────────────────────────────────────────────────────────────

struct Server {
    key: SigningKey,
    app: Router,
}

impl Server {
    fn new() -> Self {
        Self::with(None)
    }

    fn with(people: Option<People>) -> Self {
        let folder = TempDir::new().unwrap();
        let key = in_folder(folder.path()).unwrap().0;
        let parts = Parts::new();
        let modules = Router::new()
            .route("/healthz", get(async || "ok"))
            .route("/api/tracker/issues/{id}", get(async || "an issue"))
            .route(
                "/api/tracker/issues",
                post(async || StatusCode::INTERNAL_SERVER_ERROR),
            )
            .route("/api/tracker/slow", get(std::future::pending::<()>))
            .route("/api/tracker/broken", get(broken))
            .merge(parts.page.router());
        let mut of_people = Registry::default();
        let sign_in = SignIn::new(key.clone(), people, Allowed::default());
        sign_in.register(&mut of_people);
        parts.page.add(Arc::new(of_people));
        let settings = Settings::for_tests(key.clone());
        let app = front_door::before(modules, settings, &parts.http);
        Self { key, app }
    }

    fn request(&self, method: &str, path: &str, role: &str) -> Request {
        let claims = JwtClaims {
            sub: "somebody".into(),
            email: "somebody@example.com".into(),
            roles: vec![role.into()],
            tenant_id: Some("acme".into()),
            exp: Utc::now().timestamp() as usize + 60,
        };
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header("host", "127.0.0.1:8080");
        if !role.is_empty() {
            let token = self.key.sign(&claims).unwrap();
            request = request.header("authorization", format!("Bearer {token}"));
        }
        request.body(Body::empty()).unwrap()
    }

    async fn ask(&self, method: &str, path: &str, role: &str) -> u16 {
        let request = self.request(method, path, role);
        let answer = self.app.clone().oneshot(request).await.unwrap();
        answer.status().as_u16()
    }

    /// The type of the content and the numbers.
    async fn numbers(&self, accept: Option<&str>) -> (String, String) {
        let mut request = self.request("GET", PATH, "platform_admin");
        if let Some(accept) = accept {
            let accept = accept.parse().unwrap();
            request.headers_mut().insert(header::ACCEPT, accept);
        }
        let answer = self.app.clone().oneshot(request).await.unwrap();
        assert_eq!(answer.status(), 200);
        let kind = answer.headers()[header::CONTENT_TYPE].to_str().unwrap();
        let kind = kind.to_owned();
        let body = to_bytes(answer.into_body(), 1 << 20).await.unwrap();
        (kind, String::from_utf8(body.to_vec()).unwrap())
    }
}

/// The numbers of one part.
pub fn text(part: &Registry) -> String {
    let mut text = String::new();
    prometheus_text::encode(&mut text, part).unwrap();
    text
}

/// The value of the series with this name and these labels.
pub fn value(numbers: &str, series: &str) -> Option<f64> {
    let line = numbers.lines().find_map(|line| line.strip_prefix(series))?;
    line.strip_prefix(' ')?.parse().ok()
}

fn requests(method: &str, route: &str, code: u16) -> String {
    format!(r#"cave_http_requests_total{{method="{method}",route="{route}",code="{code}"}}"#)
}

// ── Who may read it, and how ────────────────────────────────────────────────

#[tokio::test]
async fn it_is_for_the_administrator_of_the_platform() {
    let server = Server::new();
    for (role, expected) in [
        ("", 401),
        ("viewer", 403),
        ("auditor", 403),
        ("developer", 403),
        ("tenant_admin", 403),
        ("platform_admin", 200),
    ] {
        assert_eq!(server.ask("GET", PATH, role).await, expected, "{role}");
    }
}

#[tokio::test]
async fn the_client_says_which_format_it_wants() {
    const PROMETHEUS: &str = "text/plain; version=0.0.4; charset=utf-8";
    const OPEN: &str = "application/openmetrics-text; version=1.0.0; charset=utf-8";
    let server = Server::new();
    server.ask("GET", "/healthz", "").await;
    for (accept, expected) in [
        (None, PROMETHEUS),
        (Some("*/*"), PROMETHEUS),
        (Some("text/html"), PROMETHEUS),
        // What Prometheus 3 sends, and what it sends for native histograms.
        (
            Some(
                "application/openmetrics-text;version=1.0.0;escaping=allow-utf-8;q=0.6,\
                 application/openmetrics-text;version=0.0.1;q=0.5,\
                 text/plain;version=1.0.0;escaping=allow-utf-8;q=0.4,\
                 text/plain;version=0.0.4;q=0.3,*/*;q=0.2",
            ),
            OPEN,
        ),
        (
            Some(
                "application/vnd.google.protobuf;proto=io.prometheus.client.MetricFamily;\
                 encoding=delimited;q=0.6,application/openmetrics-text;version=1.0.0;q=0.5,\
                 text/plain;version=0.0.4;q=0.3",
            ),
            OPEN,
        ),
        (
            Some("application/openmetrics-text;q=0.2, text/plain"),
            PROMETHEUS,
        ),
        (
            Some("application/openmetrics-text;version=2.0.0"),
            PROMETHEUS,
        ),
        (Some("application/openmetrics-text;q=0"), PROMETHEUS),
    ] {
        let (kind, numbers) = server.numbers(accept).await;
        assert_eq!(kind, expected, "{accept:?}");
        let open = expected == OPEN;
        assert_eq!(numbers.ends_with("# EOF\n"), open, "{accept:?}");
        // The name of a counter has its end in one of the two only.
        let kind = "# TYPE cave_http_requests counter\n";
        assert_eq!(numbers.contains(kind), open, "{accept:?}");
        let found = value(&numbers, &requests("GET", "/healthz", 200));
        assert_eq!(found, Some(1.0), "{accept:?}");
    }
}

// ── The front door ──────────────────────────────────────────────────────────

#[tokio::test]
async fn a_request_counts_for_the_pattern_of_its_route() {
    let server = Server::new();
    for path in ["/api/tracker/issues/1", "/api/tracker/issues/secret-name"] {
        assert_eq!(server.ask("GET", path, "viewer").await, 200);
    }
    for (method, path, role, status) in [
        ("POST", "/api/tracker/issues", "developer", 500),
        ("BREW", "/api/tracker/issues", "developer", 405),
        ("GET", "/api/tracker/issues/1", "", 401),
        ("GET", "/api/tracker/issues/1", "nobody", 403),
        ("GET", "/there/is/nothing", "", 401),
        ("GET", "/there/is/nothing", "viewer", 404),
    ] {
        let found = server.ask(method, path, role).await;
        assert_eq!(found, status, "{method} {path} {role}");
    }
    let (_, numbers) = server.numbers(None).await;
    for (series, expected) in [
        (requests("GET", "/api/tracker/issues/{id}", 200), 2.0),
        (requests("POST", "/api/tracker/issues", 500), 1.0),
        (requests("other", "/api/tracker/issues", 405), 1.0),
        // Who is not let in makes no series for a route.
        (requests("GET", "refused", 401), 2.0),
        (requests("GET", "refused", 403), 1.0),
        (requests("GET", "none", 404), 1.0),
    ] {
        assert_eq!(value(&numbers, &series), Some(expected), "{series}");
    }
    let times = r#"cave_http_request_duration_seconds_count{route="/api/tracker/issues/{id}"}"#;
    assert_eq!(value(&numbers, times), Some(2.0));
    // Nobody can be recognized: neither what was asked for, nor by whom.
    for word in ["secret-name", "somebody", "acme", "BREW", "nothing"] {
        assert!(!numbers.contains(word), "{word}");
    }
}

/// A browser asks what a page of another origin may do. The answer is no
/// refusal, and no module gives it.
#[tokio::test]
async fn a_question_of_a_browser_is_no_refusal() {
    let server = Server::new();
    let mut ask = server.request("OPTIONS", "/api/tracker/issues", "");
    let headers = ask.headers_mut();
    headers.insert("origin", "https://portal.example.com".parse().unwrap());
    headers.insert("access-control-request-method", "POST".parse().unwrap());
    let answer = server.app.clone().oneshot(ask).await.unwrap();
    assert_eq!(answer.status(), 200);
    let (_, numbers) = server.numbers(None).await;
    let of = |route| value(&numbers, &requests("OPTIONS", route, 200));
    assert_eq!((of("preflight"), of("refused")), (Some(1.0), None));
}

#[tokio::test]
async fn a_client_that_goes_away_counts_too() {
    let server = Server::new();
    let slow = server.request("GET", "/api/tracker/slow", "viewer");
    let slow = tokio::spawn(server.app.clone().oneshot(slow));
    let in_flight = "cave_http_requests_in_flight";
    // The one that asks for the numbers is on its way itself.
    while value(&server.numbers(None).await.1, in_flight) != Some(2.0) {
        tokio::task::yield_now().await;
    }
    slow.abort();
    assert!(slow.await.unwrap_err().is_cancelled());
    let (_, numbers) = server.numbers(None).await;
    assert_eq!(value(&numbers, in_flight), Some(1.0));
    let gone = requests("GET", "/api/tracker/slow", 499);
    assert_eq!(value(&numbers, &gone), Some(1.0));
}

async fn broken() {
    panic!("a mistake in a module")
}

/// The client has not gone: the connection ends because the program made a
/// mistake, and the alert for errors has to see it.
#[tokio::test]
async fn a_handler_that_panics_is_an_error_of_the_server() {
    let server = Server::new();
    let request = server.request("GET", "/api/tracker/broken", "viewer");
    let answer = tokio::spawn(server.app.clone().oneshot(request)).await;
    assert!(answer.unwrap_err().is_panic());
    let (_, numbers) = server.numbers(None).await;
    let of = |code| value(&numbers, &requests("GET", "/api/tracker/broken", code));
    assert_eq!((of(500), of(499)), (Some(1.0), None));
    assert_eq!(value(&numbers, "cave_http_requests_in_flight"), Some(1.0));
}

// ── The process ─────────────────────────────────────────────────────────────

#[test]
fn the_files_of_the_system_are_read_as_they_are_written() {
    // A program can have brackets and spaces in its name.
    let stat = "7 (a) b (c) S 1 7 7 0 -1 4194304 100 0 0 0 250 50 0 0 20 0 9 0 12345 \
                1048576 2560 18446744073709551615 1 1 0 0 0 0 0 4096 0 0 0 0 17 1 0 0 0 0 0";
    let expected = Stat {
        used: 300,
        started: 12345,
        virtual_bytes: 1_048_576,
        resident_pages: 2560,
    };
    assert_eq!(Stat::read(stat), Some(expected));
    assert_eq!(Stat::read("7 (a) S 1"), None);

    let limits = "Limit                     Soft Limit           Hard Limit           Units     \n\
                  Max open files            1024                 524288               files     \n\
                  Max address space         unlimited            unlimited            bytes     \n";
    assert_eq!(limit(limits, "Max open files"), Some(1024.0));
    assert_eq!(limit(limits, "Max address space"), Some(u64::MAX as f64));
    assert_eq!(limit(limits, "Max something"), None);
}

#[tokio::test]
async fn the_numbers_of_the_process_are_those_of_the_system() {
    let server = Server::new();
    let mut files = vec![];
    let (_, before) = server.numbers(None).await;
    for _ in 0..50 {
        files.push(std::fs::File::open("/proc/self/stat").unwrap());
    }
    let (_, after) = server.numbers(None).await;
    let of = |numbers: &str, name| value(numbers, name).unwrap_or_else(|| panic!("no {name}"));

    // Other tests in this process open and close some themselves.
    let more = of(&after, "process_open_fds") - of(&before, "process_open_fds");
    assert!((25.0..=200.0).contains(&more), "{more}");
    assert!(of(&after, "process_max_fds") >= of(&after, "process_open_fds"));

    let now = Utc::now().timestamp() as f64;
    let age = now - of(&after, "process_start_time_seconds");
    assert!((-5.0..=3600.0).contains(&age), "{age}");

    let resident = of(&after, "process_resident_memory_bytes");
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let kilobytes = status.lines().find_map(|l| l.strip_prefix("VmRSS:"));
    let kilobytes = kilobytes.unwrap().trim().trim_end_matches(" kB");
    let expected = kilobytes.parse::<f64>().unwrap() * 1024.0;
    assert!((resident / expected - 1.0).abs() < 0.5, "{resident}");
    assert!(of(&after, "process_virtual_memory_bytes") > resident);

    let used = |numbers: &str| of(numbers, "process_cpu_seconds_total");
    assert!(used(&after) >= used(&before));
    assert!(of(&after, "cave_runtime_tasks") >= 0.0);
}

// ── The parts of a node ─────────────────────────────────────────────────────

#[tokio::test(start_paused = true)]
async fn a_part_of_a_node_is_ready_or_not_and_has_its_starts() {
    let node = super::node::Node::default();
    let mut registry = Registry::default();
    let board = Board::default();
    node.register(&mut registry, board.clone());
    // A server that runs no pods has no such parts.
    assert_eq!(text(&registry), "");

    let mut parts = crate::parts::Parts::new(board);
    parts.begin("names", |run| async move {
        run.ready();
        run.stop.cancelled().await;
        Ok(())
    });
    parts.begin("services", |_| async { Err("nobody is there".into()) });
    let of = |name: &str, part: &str| {
        let series = format!(r#"{name}{{part="{part}"}}"#);
        value(&text(&registry), &series)
    };
    while of("cave_part_starts_total", "services") != Some(3.0) {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(of("cave_part_ready", "names"), Some(1.0));
    assert_eq!(of("cave_part_starts_total", "names"), Some(1.0));
    assert_eq!(of("cave_part_ready", "services"), Some(0.0));
    parts.stop().await;
    assert_eq!(of("cave_part_ready", "names"), Some(0.0));

    // Nobody has looked at the network yet.
    let warnings = || value(&text(&registry), "cave_pod_network_warnings");
    assert_eq!(warnings(), None);
    for number in [Some(2), Some(0), None] {
        node.network_has(number);
        assert_eq!(warnings(), number.map(|number| number as f64));
    }
}

// ── The list of the names ───────────────────────────────────────────────────

/// Every name that the program has.
const LIST: &str = "metrics.txt";

fn observability(file: &str) -> PathBuf {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../observability");
    folder.join(file)
}

/// `name | type | labels | bounds of the buckets | what it is` for each name in
/// `numbers`.
fn names(numbers: &str) -> BTreeSet<String> {
    #[derive(Default)]
    struct Name<'a> {
        kind: &'a str,
        about: &'a str,
        labels: BTreeSet<&'a str>,
        bounds: Vec<&'a str>,
    }
    let mut found: BTreeMap<&str, Name> = BTreeMap::new();
    let mut about = "";
    let mut current = "";
    for line in numbers.lines() {
        if let Some(line) = line.strip_prefix("# HELP ") {
            about = line.split_once(' ').unwrap().1;
        } else if let Some(line) = line.strip_prefix("# TYPE ") {
            let (name, kind) = line.split_once(' ').unwrap();
            current = name;
            let new = Name {
                kind,
                about,
                ..Name::default()
            };
            let before = found.insert(name, new);
            assert!(before.is_none(), "{name} is there twice");
        } else {
            let labels = line.split_once('{').map_or("", |(_, rest)| rest);
            let name = found.get_mut(current).unwrap();
            // No value in the numbers of these tests has a comma or a quotation
            // mark in it.
            for label in labels.split(',').filter(|label| !label.is_empty()) {
                let (label, value) = label.split_once("=\"").unwrap();
                let value = value.split('"').next().unwrap();
                if label != "le" {
                    name.labels.insert(label);
                } else if !name.bounds.contains(&value) {
                    name.bounds.push(value);
                }
            }
        }
    }
    let line = |(name, of): (&str, Name)| {
        let labels = of.labels.into_iter().collect::<Vec<_>>().join(",");
        let (kind, bounds, about) = (of.kind, of.bounds.join(","), of.about);
        format!("{name} | {kind} | {labels} | {bounds} | {about}")
    };
    found.into_iter().map(line).collect()
}

/// The program that makes the list. If a name is new, gone or changed:
///
/// - run this test with `CAVE_WRITE_METRICS=1`, and look at what has changed;
/// - a name that people use already stays as it is; if it cannot, the changelog
///   says what has come in its place.
#[tokio::test]
async fn every_name_is_in_the_list() {
    let folder = TempDir::new().unwrap();
    let (people, _) = People::open(folder.path()).await.unwrap();
    let server = Server::with(Some(people));
    server.ask("GET", "/healthz", "").await;
    let (_, mut numbers) = server.numbers(None).await;
    // A node of two, which has all that a node which is alone has, and more.
    let folder = TempDir::new().unwrap();
    let peers = "2:127.0.0.1:1";
    init(folder.path(), "c", "127.0.0.1:0", "multi", peers, 1, false).unwrap();
    let cluster = ClusterRuntime::load(Some(folder.path())).await;
    let cluster = cluster.unwrap().unwrap();
    let call = Request::post("/etcdserverpb.Maintenance/Status")
        .version(axum::http::Version::HTTP_2)
        .header(header::CONTENT_TYPE, "application/grpc")
        // A message without anything in it.
        .body(Body::from(vec![0; 5]));
    let answer = cluster.routes_of_etcd(None).oneshot(call.unwrap()).await;
    to_bytes(answer.unwrap().into_body(), 1 << 20)
        .await
        .unwrap();
    let (node, board) = (super::node::Node::default(), Board::default());
    let mut of_node = Registry::default();
    node.register(&mut of_node, board.clone());
    node.network_has(Some(0));
    let mut parts = crate::parts::Parts::new(board);
    parts.begin("names", |_| std::future::pending());
    numbers += &text(&of_node);
    numbers += &text(&cluster.numbers.part);
    numbers += &text(&cluster.numbers.etcd);
    let is = names(&numbers);
    let file = observability(LIST);
    if std::env::var_os("CAVE_WRITE_METRICS").is_some() {
        let list: String = is.iter().map(|line| format!("{line}\n")).collect();
        std::fs::write(&file, list).unwrap();
    }
    let written = std::fs::read_to_string(&file).unwrap_or_default();
    let was = written.lines().map(str::to_owned).collect();
    let new: Vec<_> = is.difference(&was).collect();
    let gone: Vec<_> = was.difference(&is).collect();
    assert!(
        new.is_empty() && gone.is_empty(),
        "observability/{LIST} is not up to date: new {new:#?}, gone {gone:#?}"
    );
}

/// The names that the originals have, with the type, the labels and the bounds of
/// each.
fn originals() -> BTreeMap<String, (String, BTreeSet<String>, String)> {
    let mut found = BTreeMap::new();
    for (file, text) in all("originals") {
        if !file.ends_with(".txt") {
            continue;
        }
        for line in text.lines().filter(|line| !line.starts_with('#')) {
            let parts: Vec<_> = line.split('|').map(str::trim).collect();
            let labels = parts[2].split(',').map(str::to_owned).collect();
            let (kind, bounds) = (parts[1].to_owned(), parts[3].to_owned());
            found.insert(parts[0].to_owned(), (kind, labels, bounds));
        }
    }
    found
}

/// A dashboard that somebody has for an original works here, too.
#[test]
fn a_name_of_an_original_means_the_same() {
    let originals = originals();
    let list = std::fs::read_to_string(observability(LIST)).unwrap();
    for line in list.lines() {
        let [name, kind, labels, bounds, _] = line.split(" | ").collect::<Vec<_>>()[..] else {
            panic!("{line}");
        };
        // Those of the process are of the client library, which each of them has.
        if name.starts_with("cave_") || name.starts_with("process_") {
            assert!(!originals.contains_key(name), "{name}");
            continue;
        }
        let (of, has, theirs) = originals
            .get(name)
            .unwrap_or_else(|| panic!("no original has {name}, so it begins with cave_"));
        assert_eq!((kind, bounds), (&**of, &**theirs), "{name}");
        let labels = labels.split(',').filter(|label| !label.is_empty());
        for label in labels {
            assert!(has.contains(label), "{name} has no {label} there");
        }
    }
}

// ── The dashboards and the alerts ───────────────────────────────────────────

/// The labels of each series that Prometheus can have, by its name.
fn series() -> BTreeMap<String, BTreeSet<String>> {
    let list = std::fs::read_to_string(observability(LIST)).unwrap();
    let mut series = BTreeMap::new();
    // Prometheus makes this one itself.
    series.insert("up".to_owned(), BTreeSet::new());
    for line in list.lines() {
        let [name, kind, labels, ..] = line.split(" | ").collect::<Vec<_>>()[..] else {
            panic!("{line}");
        };
        let labels: BTreeSet<_> = labels.split(',').map(str::to_owned).collect();
        if kind != "histogram" {
            series.insert(name.to_owned(), labels);
            continue;
        }
        for end in ["_sum", "_count", "_bucket"] {
            let mut labels = labels.clone();
            if end == "_bucket" {
                labels.insert("le".into());
            }
            series.insert(format!("{name}{end}"), labels);
        }
    }
    for labels in series.values_mut() {
        labels.extend(["job".into(), "instance".into()]);
    }
    series
}

/// The selectors in `expression`, each with the labels that are asked for
/// around it.
fn selectors(expression: &Expr, asked: &[String], found: &mut Vec<(String, Vec<String>)>) {
    let mut below = |expression: &Expr| selectors(expression, asked, found);
    match expression {
        Expr::NumberLiteral(_) | Expr::StringLiteral(_) => {}
        Expr::VectorSelector(selector) => {
            let mut labels = asked.to_vec();
            labels.extend(selector.matchers.iter().map(|matcher| matcher.name.clone()));
            labels.retain(|label| label != "__name__");
            let name = selector.name.clone().expect("a selector with a name");
            found.push((name, labels));
        }
        Expr::MatrixSelector(range) => below(&Expr::VectorSelector(range.selector.clone())),
        Expr::Subquery(query) => below(&query.expr),
        Expr::Unary(unary) => below(&unary.expr),
        Expr::Binary(both) => {
            below(&both.lhs);
            below(&both.rhs);
        }
        Expr::Call(call) => call.args.iter().for_each(below),
        Expr::Aggregate(aggregate) => {
            let mut asked = asked.to_vec();
            asked.extend(aggregate.grouping.labels.clone());
            selectors(&aggregate.expr, &asked, found);
        }
    }
}

/// What is wrong with an expression.
fn wrong(expression: &str, series: &BTreeMap<String, BTreeSet<String>>) -> Vec<String> {
    let parsed = match parse(&expression.replace("$__rate_interval", "5m")) {
        Ok(parsed) => parsed,
        Err(error) => return vec![format!("{error}: {expression}")],
    };
    let mut found = vec![];
    selectors(&parsed, &[], &mut found);
    let mut wrong = vec![];
    for (name, labels) in found {
        let Some(has) = series.get(&name) else {
            wrong.push(format!("there is no {name}: {expression}"));
            continue;
        };
        let missing = labels.iter().filter(|label| !has.contains(*label));
        wrong.extend(missing.map(|label| format!("{name} has no {label}: {expression}")));
    }
    wrong
}

#[test]
fn an_expression_that_nothing_answers_is_seen() {
    let series = series();
    for good in [
        "up == 0",
        r#"sum by (route) (rate(cave_http_requests_total{job="x"}[$__rate_interval]))"#,
        "histogram_quantile(0.9, sum by (le) (rate(cave_http_request_duration_seconds_bucket[5m])))",
    ] {
        assert_eq!(wrong(good, &series), [""; 0]);
    }
    for (bad, why) in [
        ("etcd_server_total > 1", "there is no etcd_server_total"),
        (
            "sum by (tenant_id) (cave_http_requests_total)",
            "has no tenant_id",
        ),
        (
            r#"rate(cave_http_requests_total{verb="GET"}[5m])"#,
            "has no verb",
        ),
        ("cave_http_request_duration_seconds", "there is no"),
        ("sum by (", "sum by ("),
    ] {
        let wrong = wrong(bad, &series);
        assert_eq!(wrong.len(), 1, "{bad}");
        assert!(wrong[0].contains(why), "{wrong:?}");
    }
}

fn all(folder: &str) -> Vec<(String, String)> {
    let files = std::fs::read_dir(observability(folder)).unwrap();
    let files = files.map(|file| file.unwrap());
    let read = |file: std::fs::DirEntry| {
        let text = std::fs::read_to_string(file.path()).unwrap();
        (file.file_name().into_string().unwrap(), text)
    };
    let files: Vec<_> = files.map(read).collect();
    assert!(!files.is_empty());
    files
}

#[test]
fn the_dashboards_ask_for_what_there_is() {
    let series = series();
    for (file, text) in all("dashboards") {
        let dashboard: Value = serde_json::from_str(&text).unwrap();
        for panel in dashboard["panels"].as_array().unwrap() {
            for target in panel["targets"].as_array().unwrap() {
                let expression = target["expr"].as_str().unwrap();
                assert_eq!(wrong(expression, &series), [""; 0], "{file}");
            }
        }
        for variable in dashboard["templating"]["list"].as_array().unwrap() {
            let query = variable["query"].as_str().unwrap();
            if let Some(query) = query.strip_prefix("label_values(") {
                let (name, label) = query.strip_suffix(')').unwrap().split_once(", ").unwrap();
                assert!(series[name].contains(label), "{file}: {query}");
            }
        }
    }
}

#[test]
fn the_alerts_ask_for_what_there_is_and_the_runbook_says_what_to_do() {
    let series = series();
    let runbook = observability("../docs/runbook/11-numbers-and-alerts.md");
    let runbook = std::fs::read_to_string(runbook).unwrap();
    let mut told = BTreeSet::new();
    for (file, text) in all("alerts") {
        let groups: Value = serde_yaml::from_str(&text).unwrap();
        for rule in groups["groups"][0]["rules"].as_array().unwrap() {
            let name = rule["alert"].as_str().unwrap();
            let expression = rule["expr"].as_str().unwrap();
            assert_eq!(wrong(expression, &series), [""; 0], "{file}: {name}");
            let place = rule["annotations"]["runbook_url"].as_str().unwrap();
            let end = format!(
                "/docs/runbook/11-numbers-and-alerts.md#{}",
                name.to_lowercase()
            );
            assert!(place.ends_with(&end), "{place}");
            told.insert(name.to_owned());
        }
    }
    let headings = runbook
        .lines()
        .filter_map(|line| line.strip_prefix("### Cave"));
    let headings: BTreeSet<_> = headings.map(|name| format!("Cave{name}")).collect();
    assert_eq!(told, headings, "the alerts, and those in the runbook");
}
