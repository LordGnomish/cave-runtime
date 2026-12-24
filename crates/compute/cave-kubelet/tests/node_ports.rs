// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Probes over the network, to servers in the network of a pod and to those
//! of the computer; and logs while they grow and move.

#![cfg(target_os = "linux")]

#[path = "common/needs.rs"]
mod needs;

use bytes::Bytes;
use cave_cri::log_v2::{LogWriter, Stream};
use cave_cri::models::LogConfig;
use cave_cri::pod_sandbox::{PodSandbox, PodSandboxes, SandboxRequest};
use cave_cri::runtime::EngineOptions;
use cave_kubelet::node::logs::{self, Wanted};
use cave_kubelet::node::probing::{ask, Target};
use cave_kubelet::probe::{HttpScheme, ProbeAction, ProbeResult, ProbeSpec};
use http::{Request, Response};
use http_body_util::{combinators::BoxBody, BodyExt, Full, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper_util::rt::{TokioExecutor, TokioIo};
use std::convert::Infallible;
use std::net::TcpListener;
use std::os::fd::AsFd;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

type Body = BoxBody<Bytes, Infallible>;

fn text(status: u16, text: &str) -> Response<Body> {
    let body = Full::new(Bytes::copy_from_slice(text.as_bytes())).boxed();
    Response::builder().status(status).body(body).unwrap()
}

fn to(place: &str) -> Response<Body> {
    let mut answer = text(302, "");
    answer
        .headers_mut()
        .insert("location", place.parse().unwrap());
    answer
}

/// The answer of a gRPC health server: `status` is a number of
/// `ServingStatus`, `code` one of gRPC.
fn health(status: u8, code: &'static str) -> Response<Body> {
    let message = Bytes::from(vec![0, 0, 0, 0, 2, 0x08, status]);
    let mut trailers = http::HeaderMap::new();
    trailers.insert("grpc-status", code.parse().unwrap());
    let frames = [Ok(Frame::data(message)), Ok(Frame::trailers(trailers))];
    let body = StreamBody::new(futures::stream::iter(frames)).boxed();
    Response::builder().body(body).unwrap()
}

async fn answer(request: Request<Incoming>) -> Result<Response<Body>, Infallible> {
    let headers = request.headers();
    let header = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
    };
    Ok(match request.uri().path() {
        "/ok" => text(200, "fine"),
        "/bad" => text(500, "broken"),
        "/header" if header("x-own") == "yes" && header("host") == "example.org" => text(200, ""),
        "/slow" => {
            tokio::time::sleep(Duration::from_secs(5)).await;
            text(200, "late")
        }
        "/to-ok" => to("/ok"),
        "/to-bad" => to("/bad"),
        "/away" => to("http://192.0.2.1/nowhere"),
        "/around" => to("/around"),
        "/grpc.health.v1.Health/Check" => {
            let body = request.into_body().collect().await.unwrap().to_bytes();
            match &body[..] {
                [0, 0, 0, 0, 0] => health(1, "0"),
                [0, 0, 0, 0, 5, 0x0a, 3, b's', b'i', b'c'] => health(2, "0"),
                _ => health(0, "5"),
            }
        }
        _ => text(404, ""),
    })
}

/// A server that listens where `make` binds it. Returns its port.
fn serve(listener: TcpListener, tls: Option<tokio_rustls::TlsAcceptor>) -> u16 {
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    let listener = tokio::net::TcpListener::from_std(listener).unwrap();
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let tls = tls.clone();
            tokio::spawn(async move {
                let builder = hyper_util::server::conn::auto::Builder::new(TokioExecutor::new());
                let service = hyper::service::service_fn(answer);
                match tls {
                    None => {
                        let io = TokioIo::new(stream);
                        builder.serve_connection(io, service).await.ok();
                    }
                    Some(tls) => {
                        let Ok(stream) = tls.accept(stream).await else {
                            return;
                        };
                        let io = TokioIo::new(stream);
                        builder.serve_connection(io, service).await.ok();
                    }
                }
            });
        }
    });
    port
}

fn http(port: u16, path: &str) -> ProbeSpec {
    ProbeSpec::http_get(port, path)
}

async fn result(spec: &ProbeSpec, target: &Target) -> ProbeResult {
    ask(spec, target).await.0
}

const GOOD: ProbeResult = ProbeResult::Success;
const BAD: ProbeResult = ProbeResult::Failure;

#[tokio::test]
async fn an_answer_is_good_or_not() {
    let port = serve(TcpListener::bind("127.0.0.1:0").unwrap(), None);
    let target = Target {
        ip: Some("127.0.0.1".parse().unwrap()),
        netns: None,
    };
    for (path, expected) in [
        ("/ok", GOOD),
        ("/bad", BAD),
        ("/slow", BAD),
        ("/to-ok", GOOD),
        ("/to-bad", BAD),
        ("/away", GOOD),
        ("/around", BAD),
        ("/header", BAD),
        ("ok", GOOD),
    ] {
        assert_eq!(result(&http(port, path), &target).await, expected, "{path}");
    }
    let mut with_headers = http(port, "/header");
    if let ProbeAction::HttpGet { http_headers, .. } = &mut with_headers.action {
        *http_headers = [("X-Own", "yes"), ("Host", "example.org")]
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .into();
    }
    assert_eq!(result(&with_headers, &target).await, GOOD);
    let (_, why) = ask(&http(port, "/bad"), &target).await;
    assert_eq!(why, "HTTP probe failed with statuscode: 500");
    assert_eq!(result(&ProbeSpec::tcp(port), &target).await, GOOD);
    let mut grpc = ProbeSpec::grpc(port);
    assert_eq!(result(&grpc, &target).await, GOOD);
    for (service, expected) in [("sic", BAD), ("other", BAD)] {
        let service = Some(service.to_string());
        grpc.action = ProbeAction::Grpc { port, service };
        assert_eq!(result(&grpc, &target).await, expected);
    }
    // Nobody listens there.
    let closed = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = closed.local_addr().unwrap().port();
    drop(closed);
    assert_eq!(result(&ProbeSpec::tcp(port), &target).await, BAD);
    assert_eq!(result(&http(port, "/ok"), &target).await, BAD);
    assert_eq!(result(&ProbeSpec::grpc(port), &target).await, BAD);
}

#[tokio::test]
async fn a_certificate_nobody_knows_is_good_enough() {
    let made = rcgen::generate_simple_self_signed(["somebody.example".into()]).unwrap();
    let key = rustls::pki_types::PrivatePkcs8KeyDer::from(made.key_pair.serialize_der());
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![made.cert.der().clone()], key.into())
        .unwrap();
    let tls = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let port = serve(TcpListener::bind("127.0.0.1:0").unwrap(), Some(tls));
    let target = Target {
        ip: Some("127.0.0.1".parse().unwrap()),
        netns: None,
    };
    let mut spec = http(port, "/ok");
    assert_eq!(result(&spec, &target).await, BAD, "it speaks TLS");
    if let ProbeAction::HttpGet { scheme, .. } = &mut spec.action {
        *scheme = HttpScheme::Https;
    }
    assert_eq!(result(&spec, &target).await, GOOD);
}

async fn sandbox(dir: &Path) -> (PodSandboxes, PodSandbox) {
    let sandboxes = PodSandboxes::new(EngineOptions {
        root: dir.join("state"),
        run_dir: dir.join("run"),
        monitor: env!("CARGO_BIN_EXE_cave-kubelet").into(),
    });
    let request = SandboxRequest {
        hostname: "web".into(),
        ..Default::default()
    };
    let made = sandboxes.create(request).await.unwrap();
    (sandboxes, made)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_probe_goes_to_the_pod_and_not_to_the_computer() {
    if !needs::root("a_probe_goes_to_the_pod") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (sandboxes, pod) = sandbox(dir.path()).await;
    let netns = pod.network_namespace().unwrap();
    let of_pod = Target {
        ip: None,
        netns: Some(netns.clone()),
    };
    // The same number is taken on the computer and free in the pod.
    let port = serve(TcpListener::bind("127.0.0.1:0").unwrap(), None);
    assert_eq!(result(&http(port, "/ok"), &of_pod).await, BAD);
    let mut to_loopback = http(port, "/ok");
    if let ProbeAction::HttpGet { host, .. } = &mut to_loopback.action {
        *host = Some("127.0.0.1".into());
    }
    assert_eq!(result(&to_loopback, &of_pod).await, BAD);
    let listener = std::thread::spawn(move || {
        use rustix::thread::{move_into_link_name_space, LinkNameSpaceType};
        let file = std::fs::File::open(netns).unwrap();
        let kind = Some(LinkNameSpaceType::Network);
        move_into_link_name_space(file.as_fd(), kind).unwrap();
        TcpListener::bind(("127.0.0.1", port)).unwrap()
    });
    let same = serve(listener.join().unwrap(), None);
    assert_eq!(same, port);
    assert_eq!(result(&http(port, "/ok"), &of_pod).await, GOOD);
    assert_eq!(result(&to_loopback, &of_pod).await, GOOD);
    assert_eq!(result(&http(port, "/bad"), &of_pod).await, BAD);
    assert_eq!(result(&ProbeSpec::tcp(port), &of_pod).await, GOOD);
    assert_eq!(result(&ProbeSpec::grpc(port), &of_pod).await, GOOD);
    sandboxes.remove(pod.id).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn an_engine_that_is_in_use_is_shared() {
    use cave_kubelet::node::runtime::{CriRuntime, Runtime};
    let test = "an_engine_that_is_in_use_is_shared";
    if !needs::root(test) {
        return;
    }
    if let Err(why) = cave_cri::oci_runtime::find() {
        return needs::left_out(test, &why.to_string());
    }
    let dir = tempfile::tempdir().unwrap();
    let options = EngineOptions {
        root: dir.path().join("state"),
        run_dir: dir.path().join("run"),
        monitor: env!("CARGO_BIN_EXE_cave-kubelet").into(),
    };
    // The folder has one engine, and whoever has it can give it to others.
    let engine = cave_cri::runtime::ContainerEngine::new(options.clone());
    engine.check().await.unwrap();
    let why = CriRuntime::new(options.clone()).check().await.unwrap_err();
    assert!(why.contains("another program"), "{why}");
    let shared = CriRuntime::with_engine(engine, options);
    shared.check().await.unwrap();
    assert!(shared.list().await.unwrap().is_empty());
    let made = shared.create_sandbox(SandboxRequest {
        hostname: "web".into(),
        ..Default::default()
    });
    let made = made.await.unwrap();
    shared.remove_sandbox(made.id).await.unwrap();
}

/// The cgroup of a pod can be busy for a while. Nobody else waits for that.
#[tokio::test]
async fn others_go_on_while_a_cgroup_is_removed() {
    use cave_kubelet::node::compute::Limits;
    use cave_kubelet::node::runtime::{CriRuntime, Runtime};
    if !needs::root("others_go_on_while_a_cgroup_is_removed") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let runtime = Arc::new(CriRuntime::new(EngineOptions {
        root: dir.path().join("state"),
        run_dir: dir.path().join("run"),
        monitor: env!("CARGO_BIN_EXE_cave-kubelet").into(),
    }));
    let path = format!("/cave-busy-{}", std::process::id());
    let limits = Limits {
        cpu_shares: 2,
        cpu_quota: None,
        memory: None,
    };
    runtime.make_cgroup(&path, &limits).await.unwrap();
    let mut process = std::process::Command::new("sleep")
        .arg("1000")
        .spawn()
        .unwrap();
    let trees = std::fs::read_dir("/sys/fs/cgroup").unwrap().flatten();
    let trees = trees
        .map(|tree| tree.path())
        .chain(["/sys/fs/cgroup".into()]);
    let busy = trees.filter(|tree| {
        let list = tree.join(&path[1..]).join("cgroup.procs");
        std::fs::write(list, process.id().to_string()).is_ok()
    });
    assert!(busy.count() > 0);
    let (removing, name) = (runtime.clone(), path.clone());
    let removed = tokio::spawn(async move { removing.remove_cgroup(&name).await });
    let begin = std::time::Instant::now();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let waited = begin.elapsed();
    process.kill().unwrap();
    process.wait().unwrap();
    removed.await.unwrap().unwrap();
    assert!(waited < Duration::from_secs(2), "{waited:?}");
}

/// The node may have no address yet when the kubelet begins.
#[test]
fn addresses_are_looked_for_until_there_are_some() {
    use cave_kubelet::node::measure::Addresses;
    let ip: std::net::IpAddr = "192.0.2.10".parse().unwrap();
    let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let looked = count.clone();
    let found = Addresses::new(vec![], move || {
        let is_there = looked.fetch_add(1, Ordering::SeqCst) >= 2;
        is_there.then_some(ip).into_iter().collect()
    });
    assert!(found.get().is_empty() && found.get().is_empty());
    assert_eq!((found.get(), found.get()), (vec![ip], vec![ip]));
    assert_eq!(count.load(Ordering::SeqCst), 3);
    // Those that were given are the ones.
    let given = Addresses::new(vec![ip], || panic!("nobody has to look"));
    assert_eq!(given.get(), [ip]);
}

#[test]
fn as_many_files_as_allowed_can_be_open() {
    use nix::sys::resource::{getrlimit, setrlimit, Resource::RLIMIT_NOFILE};
    let (_, most) = getrlimit(RLIMIT_NOFILE).unwrap();
    setrlimit(RLIMIT_NOFILE, 512.min(most), most).unwrap();
    assert_eq!(cave_kubelet::node::measure::open_files(), most);
    assert_eq!(getrlimit(RLIMIT_NOFILE).unwrap(), (most, most));
}

// ── logs ────────────────────────────────────────────────────────────────────

fn writer(path: &Path, max_size_bytes: u64, max_files: u32) -> LogWriter {
    let config = LogConfig {
        max_size_bytes,
        max_files,
    };
    LogWriter::open(path, &config).unwrap()
}

fn all(path: &Path, wanted: &Wanted) -> String {
    let mut text = Vec::new();
    let mut sink = |piece: Vec<u8>| {
        text.extend(piece);
        true
    };
    logs::read(path, wanted, &|| true, &mut sink).unwrap();
    String::from_utf8(text).unwrap()
}

#[test]
fn a_tail_counts_lines_over_all_files() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("0.log");
    let mut writer = writer(&path, 300, 5);
    for n in 0..20 {
        writer.write(Stream::Stdout, format!("line {n}\n").as_bytes());
    }
    // One line in three pieces, and one that has no end yet.
    for piece in ["a", "b", "c\n"] {
        writer.write(Stream::Stdout, piece.as_bytes());
    }
    writer.write(Stream::Stderr, b"no end");
    assert!(dir.path().join("0.log.1").exists());
    let tail = |tail| {
        let tail = Some(tail);
        all(
            &path,
            &Wanted {
                tail,
                ..Default::default()
            },
        )
    };
    assert_eq!(tail(3), "line 19\nabc\nno end");
    assert_eq!(tail(1), "no end");
    assert_eq!(tail(0), "");
    let everything = tail(1000);
    assert!(everything.ends_with("line 18\nline 19\nabc\nno end"));
    assert_eq!(everything, all(&path, &Wanted::default()));
    let of = |stream| Wanted {
        stream: Some(stream),
        ..Default::default()
    };
    assert_eq!(all(&path, &of(Stream::Stderr)), "no end");
    let some = Wanted {
        limit_bytes: Some(9),
        tail: Some(3),
        ..Default::default()
    };
    assert_eq!(all(&path, &some), "line 19\na");
    let timed = Wanted {
        timestamps: true,
        tail: Some(2),
        ..Default::default()
    };
    let lines = all(&path, &timed);
    let line = lines.lines().next().unwrap();
    assert!(line.ends_with("Z abc") && line.starts_with("20"), "{line}");
}

#[test]
fn a_log_that_is_followed_is_whole_though_its_files_move() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("0.log");
    let mut writer = writer(&path, 2000, 10);
    writer.write(Stream::Stdout, b"line 0\n");
    let over = Arc::new(AtomicBool::new(false));
    let reader = {
        let (path, over) = (path.clone(), over.clone());
        std::thread::spawn(move || {
            let mut text = Vec::new();
            let mut sink = |piece: Vec<u8>| {
                text.extend(piece);
                true
            };
            let wanted = Wanted {
                follow: true,
                ..Default::default()
            };
            let is_over = || over.load(Ordering::SeqCst);
            logs::read(&path, &wanted, &is_over, &mut sink).unwrap();
            String::from_utf8(text).unwrap()
        })
    };
    for n in 1..1000 {
        writer.write(Stream::Stdout, format!("line {n}\n").as_bytes());
        if n % 50 == 0 {
            std::thread::sleep(Duration::from_millis(30));
        }
    }
    over.store(true, Ordering::SeqCst);
    let expected: String = (0..1000).map(|n| format!("line {n}\n")).collect();
    assert_eq!(reader.join().unwrap(), expected);
}

#[test]
fn nobody_who_left_is_waited_for() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("0.log");
    writer(&path, 2000, 10).write(Stream::Stdout, b"one\n");
    let mut pieces = 0;
    let mut sink = |_: Vec<u8>| {
        pieces += 1;
        pieces < 5
    };
    let wanted = Wanted {
        follow: true,
        ..Default::default()
    };
    logs::read(&path, &wanted, &|| false, &mut sink).unwrap();
}
