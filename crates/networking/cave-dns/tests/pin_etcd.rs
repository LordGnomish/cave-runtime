// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! etcd plugin: what `EtcdPlugin` asks etcd for, how the key-value pairs it
//! gets back become DNS answers, and what a failed synchronisation leaves
//! behind.
//!
//! Every case talks to a gRPC server of its own on the loopback interface
//! that answers `etcdserverpb.KV/Range` with canned pairs; no etcd is
//! involved. `ready` returns `Ok(())` whatever the server says: the text of a
//! failed synchronisation only reaches the log, so the log line is what is
//! pinned. Of that line the crate's own words and the server's message are
//! pinned, not how the gRPC library prints a status.

use std::net::{SocketAddr, TcpListener};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use axum::http::{HeaderMap, HeaderValue, Request, Response};
use bytes::Bytes;
use cave_dns::config::{EtcdConfig, EtcdCredentials};
use cave_dns::error::DnsResult;
use cave_dns::plugins::etcd::EtcdPlugin;
use cave_dns::plugins::{Next, Plugin, PluginChain, Protocol, QueryContext};
use cave_dns::protocol::message::make_query;
use hickory_proto::rr::RecordType;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Metadata, Subscriber};

// ── the protobuf messages of a Range call ────────────────────────────────────

fn varint(mut value: u64) -> Vec<u8> {
    let mut out = Vec::new();
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
    out
}

/// A field that holds a number.
fn number(field: u8, value: u64) -> Vec<u8> {
    [vec![field << 3], varint(value)].concat()
}

/// A field that holds bytes, a string or a message.
fn bytes(field: u8, value: &[u8]) -> Vec<u8> {
    [&[field << 3 | 2][..], &varint(value.len() as u64), value].concat()
}

/// `mvccpb.KeyValue`: key, create and mod revision, version, value.
fn key_value(key: &str, value: &str) -> Vec<u8> {
    [
        bytes(1, key.as_bytes()),
        number(2, 41),
        number(3, 42),
        number(4, 2),
        bytes(5, value.as_bytes()),
    ]
    .concat()
}

/// `etcdserverpb.RangeResponse`: header, pairs, count.
fn range_response(pairs: &[(&str, &str)]) -> Vec<u8> {
    let header = [number(1, 7), number(2, 8), number(3, 1042), number(4, 3)].concat();
    let mut message = bytes(1, &header);
    for (key, value) in pairs {
        message.extend(bytes(2, &key_value(key, value)));
    }
    message.extend(number(4, pairs.len() as u64));
    message
}

/// A message as gRPC sends it: not compressed, length, message.
fn frame(message: &[u8]) -> Vec<u8> {
    [&[0][..], &(message.len() as u32).to_be_bytes(), message].concat()
}

// ── a canned etcd ────────────────────────────────────────────────────────────

/// How the server answers a Range call.
#[derive(Clone)]
enum Answer {
    /// This message, then `grpc-status: 0`.
    Message(Vec<u8>),
    /// This message, then the end of the stream without a status.
    Unfinished(Vec<u8>),
    /// No message: this status, with its text.
    Status(&'static str, &'static str),
}

fn pairs(pairs: &[(&str, &str)]) -> Answer {
    Answer::Message(range_response(pairs))
}

/// A request as it arrived.
struct Call {
    path: String,
    headers: Vec<String>,
    body: Vec<u8>,
}

impl Call {
    /// The fields of the request message, in order: number and text. In a
    /// `RangeRequest` 1 is the key and 2 the end of the range; the other
    /// fields are numbers, which this does not accept.
    fn fields(&self) -> Vec<(u8, String)> {
        let (head, mut message) = self.body.split_at(5);
        assert_eq!(head, &frame(message)[..5], "one message, not compressed");
        let mut fields = Vec::new();
        while let [tag, length, rest @ ..] = message {
            assert_eq!(tag & 0x87, 2, "field {} is not a byte string", tag >> 3);
            assert!(*length < 0x80, "a value of more than 127 bytes");
            let (value, rest) = rest.split_at(usize::from(*length));
            fields.push((tag >> 3, String::from_utf8(value.to_vec()).unwrap()));
            message = rest;
        }
        fields
    }
}

/// A gRPC server on the loopback interface that gives the `answers` in order
/// (the last one again and again) and keeps the requests.
struct FakeEtcd {
    address: SocketAddr,
    calls: Arc<Mutex<Vec<Call>>>,
}

impl FakeEtcd {
    fn start(answers: Vec<Answer>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&calls);
        std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async move {
                    let answers: Arc<[Answer]> = answers.into();
                    let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                    while let Ok((stream, _)) = listener.accept().await {
                        let (answers, log) = (Arc::clone(&answers), Arc::clone(&log));
                        tokio::spawn(async move {
                            let mut connection = h2::server::handshake(stream).await?;
                            while let Some(call) = connection.accept().await {
                                let (request, respond) = call?;
                                let (answers, log) = (Arc::clone(&answers), Arc::clone(&log));
                                tokio::spawn(serve(request, respond, answers, log));
                            }
                            Ok::<_, h2::Error>(())
                        });
                    }
                });
        });
        Self { address, calls }
    }

    fn url(&self) -> String {
        format!("http://{}", self.address)
    }

    /// The fields of every request message so far, in order of arrival.
    fn ranges(&self) -> Vec<Vec<(u8, String)>> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .map(|call| {
                assert_eq!(call.path, "/etcdserverpb.KV/Range");
                call.fields()
            })
            .collect()
    }
}

async fn serve(
    request: Request<h2::RecvStream>,
    mut respond: h2::server::SendResponse<Bytes>,
    answers: Arc<[Answer]>,
    calls: Arc<Mutex<Vec<Call>>>,
) -> Result<(), h2::Error> {
    let (head, mut stream) = request.into_parts();
    let mut body = Vec::new();
    while let Some(chunk) = stream.data().await {
        let chunk = chunk?;
        stream.flow_control().release_capacity(chunk.len())?;
        body.extend_from_slice(&chunk);
    }
    let mut headers: Vec<String> = head.headers.keys().map(|k| k.to_string()).collect();
    headers.sort();
    let nth = {
        let mut calls = calls.lock().unwrap();
        calls.push(Call {
            path: head.uri.path().to_string(),
            headers,
            body,
        });
        calls.len()
    };

    let response = Response::builder().header("content-type", "application/grpc");
    match &answers[nth.min(answers.len()) - 1] {
        Answer::Message(message) => {
            let mut body = respond.send_response(response.body(()).unwrap(), false)?;
            body.send_data(frame(message).into(), false)?;
            let mut trailers = HeaderMap::new();
            trailers.insert("grpc-status", HeaderValue::from_static("0"));
            body.send_trailers(trailers)
        }
        Answer::Unfinished(message) => respond
            .send_response(response.body(()).unwrap(), false)?
            .send_data(frame(message).into(), true),
        Answer::Status(code, text) => {
            let response = response
                .header("grpc-status", *code)
                .header("grpc-message", *text);
            respond
                .send_response(response.body(()).unwrap(), true)
                .map(|_| ())
        }
    }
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

// ── a chain with the plugin, its synchronisations, the questions after them ──

/// Stands behind the etcd plugin in the chain and counts the queries it is
/// handed.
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

struct Dns {
    chain: PluginChain,
    passed_on: Arc<PassedOn>,
    runtime: tokio::runtime::Runtime,
}

impl Dns {
    fn new(config: EtcdConfig) -> Self {
        let passed_on = Arc::new(PassedOn::default());
        let plugins: Vec<Arc<dyn Plugin>> = vec![
            Arc::new(EtcdPlugin::new(config)),
            Arc::clone(&passed_on) as Arc<dyn Plugin>,
        ];
        Self {
            chain: PluginChain::new(plugins),
            passed_on,
            runtime: tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap(),
        }
    }

    /// Runs `ready`, which must return `Ok(())`: the log lines of the crate
    /// meanwhile. The plugin sets no time limit of its own, so there is one
    /// here: a case that waits for ever is to fail, not to hang.
    fn sync(&self) -> Vec<String> {
        let lines = Arc::new(Mutex::new(Vec::new()));
        let _log = tracing::subscriber::set_default(Capture(Arc::clone(&lines)));
        self.runtime
            .block_on(async {
                tokio::time::timeout(Duration::from_secs(20), self.chain.ready_all()).await
            })
            .expect("ready returns")
            .unwrap();
        lines.lock().unwrap().clone()
    }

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

fn endpoints(endpoints: &[String]) -> EtcdConfig {
    EtcdConfig {
        endpoints: endpoints.to_vec(),
        ..EtcdConfig::default()
    }
}

/// How every failed synchronisation starts in the log.
const FAILED: &str = "WARN etcd: initial sync failed (continuing) error=Etcd error: ";

/// The one line of a failed synchronisation, without `FAILED`.
fn failure(log: &[String]) -> &str {
    let [line] = log else {
        panic!("one line expected: {log:?}");
    };
    line.strip_prefix(FAILED)
        .unwrap_or_else(|| panic!("not a failed synchronisation: {line}"))
}

fn text(field: u8, value: &str) -> (u8, String) {
    (field, value.to_string())
}

// ── the request ──────────────────────────────────────────────────────────────

#[test]
fn the_prefix_is_read_with_one_range_call() {
    for (prefix, key, range_end) in [
        ("/skydns", "/skydns/", "/skydns0"),
        ("/skydns/", "/skydns/", "/skydns0"),
        ("/dns/zones", "/dns/zones/", "/dns/zones0"),
        ("", "/", "0"),
    ] {
        let etcd = FakeEtcd::start(vec![pairs(&[])]);
        let dns = Dns::new(EtcdConfig {
            prefix: prefix.to_string(),
            ..endpoints(&[etcd.url()])
        });

        assert_eq!(dns.sync(), ["INFO etcd plugin synced records=0"]);
        // Every key that starts with `key`: the end of the range is `key`
        // with its last byte plus one. No limit, no revision, no order.
        assert_eq!(etcd.ranges(), [[text(1, key), text(2, range_end)]]);
    }
}

#[test]
fn the_default_configuration_names_the_prefix_skydns() {
    let config = EtcdConfig::default();
    assert_eq!(config.endpoints, ["http://localhost:2379"]);
    assert_eq!(config.prefix, "/skydns");
}

#[test]
fn the_timeout_and_credentials_settings_change_nothing() {
    let etcd = FakeEtcd::start(vec![pairs(&[(
        "/skydns/org/example/www",
        r#"{"ip":"192.0.2.10"}"#,
    )])]);
    let dns = Dns::new(EtcdConfig {
        timeout_ms: 0,
        credentials: Some(EtcdCredentials {
            username: "dns".into(),
            password: "not-sent".into(),
        }),
        ..endpoints(&[etcd.url()])
    });

    assert_eq!(dns.sync(), ["INFO etcd plugin synced records=1"]);
    // One Range call and no Authenticate call before it; no header carries a
    // token, a deadline or a condition.
    assert_eq!(etcd.ranges(), [[text(1, "/skydns/"), text(2, "/skydns0")]]);
    assert_eq!(
        etcd.calls.lock().unwrap()[0].headers,
        ["content-type", "te", "user-agent"]
    );
}

#[test]
fn an_endpoint_without_a_scheme_is_plain_http() {
    let etcd = FakeEtcd::start(vec![pairs(&[])]);
    let dns = Dns::new(endpoints(&[etcd.address.to_string()]));

    assert_eq!(dns.sync(), ["INFO etcd plugin synced records=0"]);
    assert_eq!(etcd.ranges().len(), 1);
}

#[test]
fn one_of_several_endpoints_is_asked() {
    let answers = vec![pairs(&[(
        "/skydns/org/example/www",
        r#"{"ip":"192.0.2.10"}"#,
    )])];
    let members = [0, 1, 2].map(|_| FakeEtcd::start(answers.clone()));
    let urls = members.each_ref().map(FakeEtcd::url);
    let dns = Dns::new(endpoints(&urls));

    assert_eq!(dns.sync(), ["INFO etcd plugin synced records=1"]);
    let calls: usize = members.iter().map(|etcd| etcd.ranges().len()).sum();
    assert_eq!(calls, 1);
}

// ── key-value pairs → answers ────────────────────────────────────────────────

#[test]
fn an_ip_becomes_an_address_record_of_its_family() {
    let etcd = FakeEtcd::start(vec![pairs(&[
        ("/skydns/org/example/www", r#"{"ip":"192.0.2.10"}"#),
        (
            "/skydns/org/example/www6",
            r#"{"ip":"2001:db8::10","ttl":60}"#,
        ),
        ("/skydns/org/example/dual", r#"{"ip":"192.0.2.50"}"#),
        ("/skydns/org/example/dual/", r#"{"ip":"192.0.2.51"}"#),
        ("/skydns//org/example/dual", r#"{"ip":"2001:db8::50"}"#),
        (
            "/skydns/org/example/ip-first",
            r#"{"host":"www.example.net","ip":"192.0.2.60"}"#,
        ),
    ])]);
    let dns = Dns::new(endpoints(&[etcd.url()]));

    // Counted are the names with their type, not the pairs.
    assert_eq!(dns.sync(), ["INFO etcd plugin synced records=5"]);
    // Without `ttl` a record lives 300 seconds.
    assert_eq!(
        dns.ask("www.example.org.", RecordType::A),
        ["www.example.org. 300 IN A 192.0.2.10"]
    );
    assert_eq!(dns.ask("www.example.org.", RecordType::AAAA), [PASSED_ON]);
    assert_eq!(
        dns.ask("www6.example.org.", RecordType::AAAA),
        ["www6.example.org. 60 IN AAAA 2001:db8::10"]
    );
    assert_eq!(dns.ask("www6.example.org.", RecordType::A), [PASSED_ON]);
    // Keys that differ only in their slashes are one name; its records keep
    // the order of the answer.
    assert_eq!(
        dns.ask("dual.example.org.", RecordType::A),
        [
            "dual.example.org. 300 IN A 192.0.2.50",
            "dual.example.org. 300 IN A 192.0.2.51",
        ]
    );
    assert_eq!(
        dns.ask("dual.example.org.", RecordType::AAAA),
        ["dual.example.org. 300 IN AAAA 2001:db8::50"]
    );
    // With both an address and a host only the address is used.
    assert_eq!(
        dns.ask("ip-first.example.org.", RecordType::A),
        ["ip-first.example.org. 300 IN A 192.0.2.60"]
    );
    assert_eq!(
        dns.ask("ip-first.example.org.", RecordType::CNAME),
        [PASSED_ON]
    );
}

#[test]
fn a_host_becomes_a_cname() {
    let etcd = FakeEtcd::start(vec![pairs(&[
        (
            "/skydns/org/example/alias",
            r#"{"host":"www.example.net","ttl":30}"#,
        ),
        (
            "/skydns/org/example/mail",
            r#"{"host":"mx.example.net","text":"not used","type":"A"}"#,
        ),
    ])]);
    let dns = Dns::new(endpoints(&[etcd.url()]));

    assert_eq!(dns.sync(), ["INFO etcd plugin synced records=2"]);
    assert_eq!(
        dns.ask("alias.example.org.", RecordType::CNAME),
        ["alias.example.org. 30 IN CNAME www.example.net."]
    );
    assert_eq!(
        dns.ask("mail.example.org.", RecordType::CNAME),
        ["mail.example.org. 300 IN CNAME mx.example.net."]
    );
    // The CNAME is not returned for an address query.
    assert_eq!(dns.ask("alias.example.org.", RecordType::A), [PASSED_ON]);
}

#[test]
fn a_value_that_is_not_json_is_logged_and_skipped() {
    let etcd = FakeEtcd::start(vec![pairs(&[
        ("/skydns/org/example/plain", "www.example.net"),
        ("/skydns/org/example/empty", ""),
        (
            "/skydns/org/example/typed",
            r#"{"ip":"192.0.2.11","ttl":"5m"}"#,
        ),
        ("/skydns/org/example/www", r#"{"ip":"192.0.2.12"}"#),
    ])]);
    let dns = Dns::new(endpoints(&[etcd.url()]));

    let bad = "WARN etcd: bad record JSON key=/skydns/org/example";
    assert_eq!(
        dns.sync(),
        [
            format!("{bad}/plain error=expected value at line 1 column 1"),
            format!("{bad}/empty error=EOF while parsing a value at line 1 column 0"),
            format!(
                "{bad}/typed error=invalid type: string \"5m\", expected u32 at line 1 column 29"
            ),
            "INFO etcd plugin synced records=1".to_string(),
        ]
    );
    for name in ["plain", "empty", "typed"] {
        assert_eq!(
            dns.ask(&format!("{name}.example.org."), RecordType::A),
            [PASSED_ON],
            "{name}"
        );
    }
    assert_eq!(
        dns.ask("www.example.org.", RecordType::A),
        ["www.example.org. 300 IN A 192.0.2.12"]
    );
}

#[test]
fn a_value_without_a_usable_address_or_host_is_skipped() {
    let etcd = FakeEtcd::start(vec![pairs(&[
        ("/skydns/org/example/text", r#"{"text":"v=1"}"#),
        ("/skydns/org/example/nothing", "{}"),
        ("/skydns/org/example/odd-ip", r#"{"ip":"192.0.2.300"}"#),
        ("/skydns/org/example/odd-host", r#"{"host":"not a name"}"#),
        ("/skydns/org/example/odd key", r#"{"ip":"192.0.2.13"}"#),
    ])]);
    let dns = Dns::new(endpoints(&[etcd.url()]));

    assert_eq!(dns.sync(), ["INFO etcd plugin synced records=0"]);
    for name in ["text", "nothing", "odd-ip", "odd-host"] {
        for rtype in [RecordType::A, RecordType::CNAME, RecordType::TXT] {
            assert_eq!(
                dns.ask(&format!("{name}.example.org."), rtype),
                [PASSED_ON],
                "{name} {rtype}"
            );
        }
    }
}

// ── the size of an answer ────────────────────────────────────────────────────

/// A Range answer of exactly `size` bytes with one usable record.
fn answer_of(size: usize) -> Answer {
    let www = ("/skydns/org/example/www", r#"{"ip":"192.0.2.10"}"#);
    let filler = |length| {
        let text = "x".repeat(length);
        range_response(&[www, ("/skydns/org/example/text", &format!("\"{text}\""))])
    };
    // The lengths before the filler take as many bytes in both messages.
    let rest = filler(size - 200).len() - (size - 200);
    let message = filler(size - rest);
    assert_eq!(message.len(), size);
    Answer::Message(message)
}

#[test]
fn an_answer_may_have_four_mebibytes_and_not_a_byte_more() {
    const LIMIT: usize = 4 * 1024 * 1024;
    let etcd = FakeEtcd::start(vec![answer_of(LIMIT), answer_of(LIMIT + 1)]);

    let dns = Dns::new(endpoints(&[etcd.url()]));
    let log = dns.sync();
    assert_eq!(log.last().unwrap(), "INFO etcd plugin synced records=1");
    assert_eq!(
        dns.ask("www.example.org.", RecordType::A),
        ["www.example.org. 300 IN A 192.0.2.10"]
    );

    let dns = Dns::new(endpoints(&[etcd.url()]));
    let log = dns.sync();
    let reason = failure(&log);
    assert!(reason.starts_with("get: grpc request error: "), "{reason}");
    assert!(
        reason
            .contains("message length too large: found 4194305 bytes, the limit is: 4194304 bytes"),
        "{reason}"
    );
    assert_eq!(dns.ask("www.example.org.", RecordType::A), [PASSED_ON]);
}

// ── failed synchronisations ──────────────────────────────────────────────────

#[test]
fn an_answer_that_is_an_error_is_logged_and_leaves_nothing_to_answer() {
    for (code, message) in [
        ("3", "etcdserver: user name is empty"),
        ("7", "etcdserver: permission denied"),
        ("14", "etcdserver: no leader"),
    ] {
        let etcd = FakeEtcd::start(vec![Answer::Status(code, message)]);
        let dns = Dns::new(endpoints(&[etcd.url()]));

        let log = dns.sync();
        let reason = failure(&log);
        assert!(reason.starts_with("get: grpc request error: "), "{reason}");
        assert!(reason.contains(&format!("{message:?}")), "{reason}");
        // It is not asked again, whatever the status.
        assert_eq!(etcd.ranges().len(), 1);
        assert_eq!(dns.ask("www.example.org.", RecordType::A), [PASSED_ON]);
    }
}

#[test]
fn an_answer_that_ends_without_a_status_is_refused() {
    // As when something between the two ends cuts the answer off. Changed with
    // etcd-client 0.20 (before, the pairs that had arrived were taken for the
    // whole answer).
    let message = range_response(&[("/skydns/org/example/www", r#"{"ip":"192.0.2.10"}"#)]);
    let etcd = FakeEtcd::start(vec![Answer::Unfinished(message)]);
    let dns = Dns::new(endpoints(&[etcd.url()]));

    let log = dns.sync();
    let reason = failure(&log);
    assert!(reason.starts_with("get: grpc request error: "), "{reason}");
    assert!(reason.contains("missing grpc-status"), "{reason}");
    assert_eq!(dns.ask("www.example.org.", RecordType::A), [PASSED_ON]);
}

#[test]
fn a_failed_synchronisation_keeps_the_records_of_the_one_before() {
    let www = "/skydns/org/example/www";
    let etcd = FakeEtcd::start(vec![
        pairs(&[(www, r#"{"ip":"192.0.2.10"}"#)]),
        Answer::Status("14", "etcdserver: no leader"),
        pairs(&[(www, r#"{"ip":"192.0.2.11"}"#)]),
    ]);
    let dns = Dns::new(endpoints(&[etcd.url()]));

    assert_eq!(dns.sync(), ["INFO etcd plugin synced records=1"]);
    failure(&dns.sync());
    assert_eq!(
        dns.ask("www.example.org.", RecordType::A),
        ["www.example.org. 300 IN A 192.0.2.10"]
    );
    // The next one that goes through replaces them.
    assert_eq!(dns.sync(), ["INFO etcd plugin synced records=1"]);
    assert_eq!(
        dns.ask("www.example.org.", RecordType::A),
        ["www.example.org. 300 IN A 192.0.2.11"]
    );
}

#[test]
fn an_endpoint_that_nobody_listens_on_is_logged_at_once() {
    // A port nothing listens on: bound, read, released.
    let closed = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let dns = Dns::new(endpoints(&[format!("http://{closed}")]));

    let start = Instant::now();
    let log = dns.sync();
    let elapsed = start.elapsed();

    // The connection is made by the first call, so it is the call that fails.
    // There is no second attempt and no pause; the limit is generous because
    // the machine may be busy.
    let reason = failure(&log);
    assert!(reason.starts_with("get: grpc request error: "), "{reason}");
    assert!(reason.contains("tcp connect error"), "{reason}");
    assert!(reason.contains("Connection refused"), "{reason}");
    assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
    assert_eq!(dns.ask("www.example.org.", RecordType::A), [PASSED_ON]);
}

#[test]
fn an_endpoint_that_closes_the_connection_is_logged_after_one_attempt() {
    // As a TCP proxy does that has no server to pass the connection on to.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let accepted = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&accepted);
    std::thread::spawn(move || {
        for connection in listener.incoming() {
            count.fetch_add(1, Ordering::SeqCst);
            drop(connection);
        }
    });
    let dns = Dns::new(endpoints(&[format!("http://{address}")]));

    // Changed with etcd-client 0.20 (before, the client connected again and
    // again, up to some thousand times in a measurement, until it gave up).
    let log = dns.sync();
    let reason = failure(&log);
    assert!(reason.starts_with("get: grpc request error: "), "{reason}");
    assert_eq!(accepted.load(Ordering::SeqCst), 1);
}

#[test]
fn an_endpoint_that_cannot_be_used_is_logged_without_a_call() {
    let etcd = FakeEtcd::start(vec![pairs(&[])]);

    // The client is built without TLS.
    let dns = Dns::new(endpoints(&[format!("https://{}", etcd.address)]));
    let log = dns.sync();
    let reason = failure(&log);
    assert!(
        reason.starts_with("connect: invalid arguments: HTTPS URLs are only supported with "),
        "{reason}"
    );

    let dns = Dns::new(endpoints(&[etcd.url(), "http://not a host".into()]));
    assert_eq!(
        failure(&dns.sync()),
        "connect: invalid uri: invalid uri character"
    );

    let dns = Dns::new(endpoints(&[]));
    assert_eq!(
        failure(&dns.sync()),
        "connect: invalid arguments: empty endpoints"
    );

    assert!(etcd.ranges().is_empty());
}
