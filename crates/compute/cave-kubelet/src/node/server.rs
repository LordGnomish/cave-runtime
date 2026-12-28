// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The HTTPS port of the kubelet, where the apiserver gets the logs for
//! `kubectl logs` (`pkg/kubelet/server/server.go`).
//!
//! Everybody has to say who they are, with a certificate of the client CA or
//! with a token that the apiserver knows, and the apiserver is asked whether
//! they may (`SubjectAccessReview`). There is no path without that.

use super::cluster::in_time;
use super::logs::{self, Wanted};
use super::pods::{Pods, View};
use super::state::InstanceState;
use super::status::ID_PREFIX;
use super::{record, request, summary};
use axum::body::{Body, Bytes};
use axum::extract::{Path, Query, Request, State};
use axum::http::{header, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get};
use axum::{Extension, Json, Router};
use cave_cri::log_v2::Stream;
use chrono::{DateTime, Utc};
use dashmap::DashMap;
use k8s_openapi::api::authentication::v1::TokenReview;
use k8s_openapi::api::authorization::v1::SubjectAccessReview;
use kube::api::{Api, PostParams};
use kube::Client;
use rcgen::{CertificateParams, KeyPair, PKCS_ECDSA_P256_SHA256};
use rustls::pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer};
use rustls::server::WebPkiClientVerifier;
use serde::Deserialize;
use serde_json::{json, Value};
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;

/// Where the port is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Listen {
    At(SocketAddr),
    /// This port at the first address of the node, as soon as it has one, and
    /// at no other: there the rest of the cluster asks for it.
    AtNode(u16),
}

/// How the port is set up.
#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub listen: Listen,
    /// The files with the certificate and the key. Without them the kubelet
    /// makes its own and signs it itself, as the one of Kubernetes does.
    pub certificate: Option<(PathBuf, PathBuf)>,
    /// The certificates (PEM) of those whose clients are believed. Without
    /// them only tokens count.
    pub client_ca: Option<Vec<u8>>,
}

/// How long an answer of the apiserver counts: yes, and no.
const YES: Duration = Duration::from_secs(120);
const NO: Duration = Duration::from_secs(10);
const HANDSHAKE: Duration = Duration::from_secs(10);
/// How long a connection may wait for its next request.
const SILENCE: Duration = Duration::from_secs(60);
/// How long a connection has to say who it is for.
const FIRST_REQUEST: Duration = Duration::from_secs(10);
/// Connections at the same time, those of them that have not said yet who
/// they are for, and logs that are read.
const CONNECTIONS: usize = 1000;
const UNKNOWN: usize = 100;
const LOGS: usize = 256;

/// The place of a connection among those nobody knows yet. It is given back
/// with the first request of somebody who is known.
#[derive(Clone)]
struct Newcomer(Arc<Mutex<Option<OwnedSemaphorePermit>>>);

impl Newcomer {
    fn place(&self) -> MutexGuard<'_, Option<OwnedSemaphorePermit>> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Returns when it has not become known in time.
    async fn stays_unknown(&self) {
        tokio::time::sleep(FIRST_REQUEST).await;
        if self.place().is_none() {
            std::future::pending().await
        }
    }
}

/// Who asks.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
struct User {
    name: String,
    uid: String,
    groups: Vec<String>,
    extra: Vec<(String, Vec<String>)>,
}

struct Server {
    pods: Arc<Pods>,
    client: Client,
    tokens: DashMap<[u8; 32], (Instant, Option<User>)>,
    answers: DashMap<(User, String, String), (Instant, bool)>,
    logs: Arc<Semaphore>,
    numbers: summary::Numbers,
}

/// A port that is open and answers nobody yet.
pub struct Open {
    listener: TcpListener,
    acceptor: tokio_rustls::TlsAcceptor,
    pub port: u16,
}

fn failed(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// Open the port, once there is an address for it.
pub async fn open(config: &ServerConfig, pods: &Pods) -> Result<Open, String> {
    let address = match config.listen {
        Listen::At(address) => address,
        Listen::AtNode(port) => loop {
            match pods.shared().addresses.get().first() {
                Some(ip) => break SocketAddr::new(*ip, port),
                None => tokio::time::sleep(Duration::from_secs(1)).await,
            }
        },
    };
    let node = &pods.shared().parts.config;
    let (certificate, key) = match &config.certificate {
        Some(files) => files.clone(),
        None => own_certificate(node, pods.shared().addresses.get())
            .map_err(|e| format!("a certificate: {e}"))?,
    };
    let chain = CertificateDer::pem_file_iter(&certificate).map_err(failed)?;
    let chain = chain.collect::<Result<Vec<_>, _>>().map_err(failed)?;
    let key = PrivateKeyDer::from_pem_file(&key).map_err(failed)?;
    let provider = cave_core::tls::provider();
    let builder = rustls::ServerConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(failed)?;
    let builder = match &config.client_ca {
        None => builder.with_no_client_auth(),
        Some(ca) => {
            let mut roots = rustls::RootCertStore::empty();
            for certificate in CertificateDer::pem_slice_iter(ca) {
                roots.add(certificate.map_err(failed)?).map_err(failed)?;
            }
            let verifier = WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider);
            // One with a token has no certificate.
            let verifier = verifier.allow_unauthenticated().build().map_err(failed)?;
            builder.with_client_cert_verifier(verifier)
        }
    };
    let mut tls = builder.with_single_cert(chain, key).map_err(failed)?;
    tls.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    let listener = TcpListener::bind(address).await;
    let listener = listener.map_err(|e| format!("{address}: {e}"))?;
    Ok(Open {
        port: listener.local_addr().map_err(failed)?.port(),
        listener,
        acceptor: tokio_rustls::TlsAcceptor::from(Arc::new(tls)),
    })
}

/// A certificate of this node that is made once and kept. One that names no
/// address, because the node has none yet, is only for this time.
pub fn own_certificate(
    node: &super::config::NodeConfig,
    ips: Vec<IpAddr>,
) -> Result<(PathBuf, PathBuf), String> {
    let folder = node.root.join("pki");
    let name = match ips.is_empty() {
        true => "without-address",
        false => "kubelet",
    };
    let files = ["crt", "key"].map(|end| folder.join(format!("{name}.{end}")));
    let files: (PathBuf, PathBuf) = files.into();
    if !ips.is_empty() && files.0.exists() && files.1.exists() {
        return Ok(files);
    }
    record::private_folder(&folder).map_err(failed)?;
    let ips = ips.iter().map(ToString::to_string);
    let names: Vec<String> = ips.chain([node.node_name.clone()]).collect();
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).map_err(failed)?;
    let params = CertificateParams::new(names).map_err(failed)?;
    let certificate = params.self_signed(&key).map_err(failed)?;
    // The key first: one without its certificate is made again.
    std::fs::write(&files.1, key.serialize_pem()).map_err(failed)?;
    std::fs::write(&files.0, certificate.pem()).map_err(failed)?;
    Ok(files)
}

/// Answer until `stop`. Of the `files` this program can have open most are for
/// the pods.
pub async fn serve(
    open: Open,
    client: Client,
    pods: Arc<Pods>,
    files: u64,
    stop: CancellationToken,
) {
    let server = Arc::new(Server {
        pods,
        client,
        tokens: DashMap::new(),
        answers: DashMap::new(),
        logs: Arc::new(Semaphore::new(LOGS)),
        numbers: summary::Numbers::default(),
    });
    let routes = routes(server);
    let most = usize::try_from(files / 4).unwrap_or(CONNECTIONS);
    let most = most.clamp(16, CONNECTIONS);
    let places = Arc::new(Semaphore::new(most));
    let unknown = Arc::new(Semaphore::new(UNKNOWN.min(most / 2)));
    let mut connections = tokio::task::JoinSet::new();
    loop {
        let accepted = tokio::select! {
            accepted = open.listener.accept() => accepted,
            Some(_) = connections.join_next() => continue,
            () = stop.cancelled() => return,
        };
        let stream = match accepted {
            Ok((stream, _)) => stream,
            Err(e) => {
                tracing::warn!("the port of the kubelet: {e}");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let place = places.clone().try_acquire_owned();
        let (Ok(place), Ok(new)) = (place, unknown.clone().try_acquire_owned()) else {
            continue;
        };
        let (acceptor, routes) = (open.acceptor.clone(), routes.clone());
        connections.spawn(async move {
            let _place = place;
            let newcomer = Newcomer(Arc::new(Mutex::new(Some(new))));
            let stream = tokio::time::timeout(HANDSHAKE, acceptor.accept(stream)).await;
            let Ok(Ok(stream)) = stream else { return };
            let certificates = stream.get_ref().1.peer_certificates();
            let user = certificates.and_then(|chain| user_of(chain.first()?));
            let service = routes
                .layer(Extension(user))
                .layer(Extension(newcomer.clone()));
            let service = hyper_util::service::TowerToHyperService::new(service);
            let io = hyper_util::rt::TokioIo::new(stream);
            let executor = hyper_util::rt::TokioExecutor::new();
            let mut builder = hyper_util::server::conn::auto::Builder::new(executor);
            // Whoever says nothing does not keep a place.
            let timer = hyper_util::rt::TokioTimer::new;
            builder.http1().timer(timer()).header_read_timeout(SILENCE);
            let mut http2 = builder.http2();
            http2.timer(timer()).keep_alive_interval(SILENCE);
            tokio::select! {
                _ = builder.serve_connection(io, service) => {}
                () = newcomer.stays_unknown() => {}
            }
        });
    }
}

/// The user a certificate is for: its common name, and its organizations as
/// groups.
fn user_of(certificate: &CertificateDer<'_>) -> Option<User> {
    use x509_parser::prelude::FromDer;
    let read = x509_parser::certificate::X509Certificate::from_der(certificate);
    let (_, certificate) = read.ok()?;
    let subject = certificate.subject();
    let name = subject.iter_common_name().next()?.as_str().ok()?;
    let groups = subject
        .iter_organization()
        .filter_map(|group| group.as_str().ok());
    let mut groups: Vec<String> = groups.map(str::to_string).collect();
    groups.push("system:authenticated".into());
    (!name.is_empty()).then(|| User {
        name: name.into(),
        groups,
        ..Default::default()
    })
}

fn routes(server: Arc<Server>) -> Router {
    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/pods", get(list_pods))
        .route("/stats/summary", get(stats))
        .route(
            "/containerLogs/{namespace}/{pod}/{container}",
            get(container_logs),
        )
        .route("/exec/{*rest}", any(no_streams))
        .route("/attach/{*rest}", any(no_streams))
        .route("/portForward/{*rest}", any(no_streams))
        .route("/run/{*rest}", any(no_streams))
        .fallback(|| async { (StatusCode::NOT_FOUND, "404 page not found\n") })
        .layer(axum::middleware::from_fn_with_state(
            server.clone(),
            allowed,
        ))
        .with_state(server)
}

async fn no_streams() -> (StatusCode, &'static str) {
    let why = "exec, attach and port-forward are not supported by this kubelet yet\n";
    (StatusCode::NOT_IMPLEMENTED, why)
}

// ── who may ─────────────────────────────────────────────────────────────────

/// Let only those through of whom the apiserver says that they may.
async fn allowed(
    State(server): State<Arc<Server>>,
    Extension(of_certificate): Extension<Option<User>>,
    Extension(newcomer): Extension<Newcomer>,
    request: Request,
    next: Next,
) -> Response {
    let token = request.headers().get(header::AUTHORIZATION);
    let token = token.and_then(|value| value.to_str().ok()?.strip_prefix("Bearer "));
    let token = token.map(|token| token.trim().to_string());
    let user = match (of_certificate, token) {
        (Some(user), _) => Some(user),
        (None, Some(token)) if !token.is_empty() => match server.user_of_token(&token).await {
            Ok(user) => user,
            Err(why) => {
                tracing::warn!("a token cannot be checked: {why}");
                None
            }
        },
        _ => None,
    };
    let Some(user) = user else {
        return (StatusCode::UNAUTHORIZED, "Unauthorized").into_response();
    };
    newcomer.place().take();
    let verb = match *request.method() {
        Method::GET | Method::HEAD => "get",
        Method::POST => "create",
        Method::PUT => "update",
        Method::PATCH => "patch",
        Method::DELETE => "delete",
        _ => return StatusCode::METHOD_NOT_ALLOWED.into_response(),
    };
    let mut why = String::new();
    for part in parts_of(request.uri().path()) {
        match server.may(&user, verb, part).await {
            Ok(true) => return next.run(request).await,
            Ok(false) => {}
            Err(e) => why = e,
        }
    }
    if !why.is_empty() {
        tracing::warn!("the apiserver cannot say who may: {why}");
        let why = format!("Authorization error (user={})", user.name);
        return (StatusCode::INTERNAL_SERVER_ERROR, why).into_response();
    }
    let node = &server.pods.shared().parts.config.node_name;
    let part = parts_of(request.uri().path()).join(" ");
    let why = format!(
        "Forbidden (user={}, verb={verb}, resource=nodes, name={node}, subresource(s)=[{part}])",
        user.name
    );
    (StatusCode::FORBIDDEN, why).into_response()
}

/// The parts of a node one has to have a right to, any of them
/// (`pkg/kubelet/server/auth.go`).
fn parts_of(path: &str) -> &'static [&'static str] {
    match path {
        "/pods" => &["pods", "proxy"],
        "/healthz" => &["healthz", "proxy"],
        path if path.starts_with("/stats/") => &["stats"],
        _ => &["proxy"],
    }
}

impl Server {
    async fn user_of_token(&self, token: &str) -> Result<Option<User>, String> {
        use sha2::Digest;
        // The token itself is not kept.
        let key: [u8; 32] = sha2::Sha256::digest(token.as_bytes()).into();
        self.tokens.retain(|_, (until, _)| *until > Instant::now());
        if let Some(known) = self.tokens.get(&key) {
            return Ok(known.1.clone());
        }
        let review = json!({"metadata": {}, "spec": {"token": token}});
        let review: TokenReview = serde_json::from_value(review).map_err(failed)?;
        let api: Api<TokenReview> = Api::all(self.client.clone());
        let answer = in_time(api.create(&PostParams::default(), &review)).await?;
        let status = answer.map_err(failed)?.status.unwrap_or_default();
        let user = status.user.filter(|_| status.authenticated == Some(true));
        let user = user.map(|user| User {
            name: user.username.unwrap_or_default(),
            uid: user.uid.unwrap_or_default(),
            groups: user.groups.unwrap_or_default(),
            extra: user.extra.unwrap_or_default().into_iter().collect(),
        });
        let user = user.filter(|user| !user.name.is_empty());
        let time = if user.is_some() { YES } else { NO };
        self.tokens
            .insert(key, (Instant::now() + time, user.clone()));
        Ok(user)
    }

    async fn may(&self, user: &User, verb: &str, part: &str) -> Result<bool, String> {
        let key = (user.clone(), verb.to_string(), part.to_string());
        self.answers.retain(|_, (until, _)| *until > Instant::now());
        if let Some(known) = self.answers.get(&key) {
            return Ok(known.1);
        }
        let extra: serde_json::Map<String, Value> = user
            .extra
            .iter()
            .map(|(name, values)| (name.clone(), json!(values)))
            .collect();
        let review = json!({"metadata": {}, "spec": {
            "user": user.name, "uid": user.uid, "groups": user.groups, "extra": extra,
            "resourceAttributes": {
                "verb": verb, "group": "", "version": "v1", "resource": "nodes",
                "subresource": part, "name": self.pods.shared().parts.config.node_name
            }
        }});
        let review: SubjectAccessReview = serde_json::from_value(review).map_err(failed)?;
        let api: Api<SubjectAccessReview> = Api::all(self.client.clone());
        let answer = in_time(api.create(&PostParams::default(), &review)).await?;
        let status = answer.map_err(failed)?.status.unwrap_or_default();
        let may = status.allowed && status.denied != Some(true);
        let time = if may { YES } else { NO };
        self.answers.insert(key, (Instant::now() + time, may));
        Ok(may)
    }
}

// ── what there is ───────────────────────────────────────────────────────────

async fn list_pods(State(server): State<Arc<Server>>) -> Json<Value> {
    let pods = server.pods.views().into_iter().map(|view| {
        let mut pod = serde_json::to_value(&*view.pod).unwrap_or_default();
        pod["status"] = view.status;
        pod
    });
    let pods: Vec<Value> = pods.collect();
    Json(json!({"kind": "PodList", "apiVersion": "v1", "metadata": {}, "items": pods}))
}

async fn stats(State(server): State<Arc<Server>>) -> Response {
    let made = tokio::task::spawn_blocking(move || server.numbers.summary(&server.pods));
    match made.await {
        Ok(summary) => Json(summary).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct LogQuery {
    follow: bool,
    previous: bool,
    timestamps: bool,
    tail_lines: Option<i64>,
    since_seconds: Option<i64>,
    since_time: Option<DateTime<Utc>>,
    limit_bytes: Option<i64>,
    stream: Option<String>,
}

fn refuse(status: StatusCode, why: String) -> Response {
    (status, why).into_response()
}

/// The number of the container whose log is wanted, and whether that one
/// still runs.
fn which(view: &View, container: &str, previous: bool) -> Result<(u32, bool), String> {
    let pod = view.pod.metadata.name.clone().unwrap_or_default();
    let lists = ["containerStatuses", "initContainerStatuses"];
    let mut told = lists
        .iter()
        .flat_map(|list| view.status[list].as_array().into_iter().flatten());
    let told = told.find(|told| told["name"] == container);
    let told = told.ok_or(format!(
        "container {container:?} in pod {pod:?} is not available"
    ))?;
    let last = &told["lastState"]["terminated"]["containerID"];
    let waiting = &told["state"]["waiting"]["reason"];
    let id = match (previous, waiting.as_str()) {
        (true, _) if last.is_null() => {
            return Err(format!(
                "previous terminated container {container:?} in pod {pod:?} not found"
            ));
        }
        (true, _) | (false, Some(_)) if !last.is_null() => last,
        (false, Some(reason)) => {
            return Err(format!(
                "container {container:?} in pod {pod:?} is waiting to start: {reason}"
            ));
        }
        _ => &told["containerID"],
    };
    let id = id
        .as_str()
        .unwrap_or_default()
        .trim_start_matches(ID_PREFIX);
    let known = view.state.get(container);
    let mut instances = known.into_iter().flat_map(|known| &known.instances);
    let instance = instances.find(|instance| instance.id.to_string() == id);
    let instance = instance.ok_or(format!("container {container:?} is gone"))?;
    let runs = !matches!(instance.state, InstanceState::Ended(_));
    Ok((instance.attempt, runs))
}

async fn container_logs(
    State(server): State<Arc<Server>>,
    Path((namespace, pod, container)): Path<(String, String, String)>,
    Query(query): Query<LogQuery>,
) -> Response {
    let Some(view) = server.pods.view(&namespace, &pod) else {
        return refuse(
            StatusCode::NOT_FOUND,
            format!("pod {pod:?} does not exist\n"),
        );
    };
    let (attempt, runs) = match which(&view, &container, query.previous) {
        Ok(found) => found,
        Err(why) => return refuse(StatusCode::BAD_REQUEST, why),
    };
    let number = |name: &str, value: Option<i64>| match value {
        Some(value) if value < 0 => Err(format!("{name} must not be negative")),
        value => Ok(value.map(|value| value as u64)),
    };
    let numbers = number("tailLines", query.tail_lines)
        .and_then(|tail| Ok((tail, number("limitBytes", query.limit_bytes)?)));
    let (tail, limit_bytes) = match numbers {
        Ok(numbers) => numbers,
        Err(why) => return refuse(StatusCode::BAD_REQUEST, why),
    };
    let since = query.since_seconds.and_then(chrono::Duration::try_seconds);
    let since = since.and_then(|since| Utc::now().checked_sub_signed(since));
    let wanted = Wanted {
        follow: query.follow && runs,
        timestamps: query.timestamps,
        tail,
        since: since.or(query.since_time),
        limit_bytes,
        stream: match query.stream.as_deref() {
            Some("Stdout") => Some(Stream::Stdout),
            Some("Stderr") => Some(Stream::Stderr),
            _ => None,
        },
    };
    let Ok(place) = server.logs.clone().try_acquire_owned() else {
        return refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            "too many logs are read".into(),
        );
    };
    let config = server.pods.shared().parts.config.clone();
    let path = request::log_file(&config, &view.pod, &container, attempt);
    let (pieces, mut text) = mpsc::channel::<Result<Bytes, std::io::Error>>(16);
    // It may follow for days, so it gets a thread and no place among those
    // that are for short work.
    let reader = std::thread::Builder::new().name("logs".into());
    let begun = reader.spawn(move || {
        let _place = place;
        let is_over = || {
            let view = server.pods.view(&namespace, &pod);
            let known = view.as_ref().and_then(|view| view.state.get(&container));
            let mut all = known.into_iter().flat_map(|known| &known.instances);
            let one = all.find(|instance| instance.attempt == attempt);
            one.is_none_or(|one| matches!(one.state, InstanceState::Ended(_)))
        };
        let mut sink = |piece: Vec<u8>| match piece.is_empty() {
            true => !pieces.is_closed(),
            false => pieces.blocking_send(Ok(piece.into())).is_ok(),
        };
        if let Err(e) = logs::read(&path, &wanted, &is_over, &mut sink) {
            pieces.blocking_send(Err(e)).ok();
        }
    });
    if let Err(e) = begun {
        return refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    let text = futures::stream::poll_fn(move |context| text.poll_recv(context));
    let kind = [(header::CONTENT_TYPE, "text/plain")];
    (kind, Body::from_stream(text)).into_response()
}
