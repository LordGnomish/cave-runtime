// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Production runtime mode driven by `<data_dir>/cluster.json`.
//!
//! When `cave-runtime serve` is launched on a data directory that was
//! provisioned with `cave-runtime cluster init`, this module:
//!
//! * loads the cluster manifest (kubeconfig path, advertise address, etc.),
//! * restores the cave-etcd KvStore from the latest snapshot on disk and
//!   replays any WAL entries written since the snapshot,
//! * spawns a dedicated TLS listener for cave-etcd on port 2379 — every PUT
//!   is fsync'd to the WAL by the watch-subscriber task in the background,
//! * spawns a dedicated TLS listener for cave-apiserver on port 6443 with
//!   the bootstrap endpoints (`/api/v1/bootstrap/{ca,join}`) and the CSR
//!   controller (`POST /api/v1/certificatesigningrequests` which signs
//!   bootstrap-token-authenticated CSRs against the cluster CA),
//! * persists an etcd snapshot on Ctrl-C / SIGTERM.
//!
//! Both ports know who is there by the certificate of the connection
//! ([`crate::cluster_tls`]), and every request on them has a decision in front
//! of it ([`crate::cluster_access`]).
//!
//! The unified runtime HTTP server on port 8080 (portal, admin endpoints,
//! and the legacy merged routers) continues to run side-by-side.

use anyhow::{Context, Result};
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use axum_server::tls_rustls::RustlsConfig;
use cave_apiserver::access::{Access, NODES};
use hyper_util::rt::TokioTimer;
use ring::{hmac, rand::SystemRandom};
use serde::{Deserialize, Serialize};
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::fs;
use tracing::{error, info, warn};

use crate::cluster::ClusterManifest;
use crate::cluster_tls::{Authority, Doorkeeper, NOBODYS_TIME, WithoutCertificate};
use crate::etcd_files::{self, EtcdLog};
use crate::metrics;
use crate::raft_core::RaftCore;
use crate::raft_driver::{self, RaftHandle};
use crate::raft_transport::{
    Peer, PeerRegistry, RaftListenerState, election_timer_loop, handle_members,
    handle_raft_message, heartbeat_loop,
};
use crate::{cluster, cluster_access, cluster_defaults, cluster_files, cluster_tls};

const ETCD_PORT: u16 = 2379;
const APISERVER_PORT: u16 = 6443;

/// Loaded cluster context that drives the production-mode listeners.
#[derive(Clone)]
pub struct ClusterRuntime {
    pub manifest: ClusterManifest,
    pub data_dir: PathBuf,
    pub etcd_store: Arc<cave_etcd::store::KvStore>,
    etcd_found: etcd_files::Found,
    /// What keeps the files of etcd, once the ports are open.
    etcd_log: Arc<OnceLock<EtcdLog>>,
    pub apiserver_store: Arc<cave_apiserver::store::ResourceStore>,
    pub bootstrap_tokens: Vec<String>,
    /// Whose certificates count at the two ports.
    pub authority: Authority,
    pub ca_key_pem: String,
    pub peer_registry: Arc<PeerRegistry>,
    /// Raft consensus state machine (shared via Mutex; the driver task
    /// + HTTP handlers all lock through this).
    pub raft: RaftHandle,
    /// What this node measures.
    pub numbers: metrics::cluster::Cluster,
}

impl ClusterRuntime {
    /// Loads the cluster in the data folder: the one that is named, or else
    /// `$CAVE_DATA_DIR`, or else `$HOME/.cave` ([`cave_core::data_dir::find`]).
    /// `Ok(None)` if there is no `cluster.json` in it — the caller goes on in
    /// development mode then.
    pub async fn load(data_dir: Option<&Path>) -> Result<Option<Self>> {
        let Some(dd) = cave_core::data_dir::find(data_dir) else {
            return Ok(None);
        };
        let manifest_path = dd.join("cluster.json");
        if !manifest_path.exists() {
            return Ok(None);
        }
        let raw = fs::read_to_string(&manifest_path)
            .await
            .with_context(|| format!("read {}", manifest_path.display()))?;
        let manifest: ClusterManifest = serde_json::from_str(&raw).context("parse cluster.json")?;

        // Before anything secret is read or written.
        let open = cluster_files::close(&dd)?;
        if !open.is_empty() {
            warn!(
                data_dir = %dd.display(),
                open = %open.join(", "),
                "these files of the cluster were open to other users of this computer and are \
                 closed now; if somebody else could have read them, a new `cave-runtime \
                 cluster init` is the clean way"
            );
        }

        // Without it nobody could be known at the ports, so there is no start
        // without it.
        let authority = Authority::read(&dd)?;

        let (etcd_store, etcd_found) = etcd_files::restore(&dd).await?;
        let apiserver_store = apiserver_persist::restore(&dd).await?;
        // On the disk before a port opens, so whatever is changed later is
        // changed after it. If that fails, the next start does it again.
        if cluster_defaults::put_in(&apiserver_store, &dd, &manifest.cluster_name)? {
            if let Err(e) = apiserver_persist::persist_snapshot(&dd, &apiserver_store).await {
                warn!(error = %e, "apiserver snapshot failed after the first objects");
            }
        }
        let bootstrap_tokens = load_bootstrap_tokens(&dd).await.unwrap_or_else(|e| {
            warn!(
                error = format!("{e:#}"),
                "no tokens for new nodes, so none can join"
            );
            Vec::new()
        });

        // The CSR controller signs kubelet leaves with it and answers 503 if it
        // is missing.
        let ca_key_pem = fs::read_to_string(dd.join("pki/ca.key"))
            .await
            .unwrap_or_default();

        info!(
            data_dir = %dd.display(),
            cluster = %manifest.cluster_name,
            tokens = bootstrap_tokens.len(),
            ca_loaded = !ca_key_pem.is_empty(),
            bootstrap_strategy = %manifest.bootstrap_strategy,
            peers = manifest.peers.len(),
            "production-mode cluster runtime loaded"
        );
        // Honest multi-node note: peer transport + heartbeat + member
        // registry are wired (this commit), but log replication and
        // safe leader election are still scope-cut.
        if manifest.bootstrap_strategy != "single" || !manifest.peers.is_empty() {
            info!(
                bootstrap_strategy = %manifest.bootstrap_strategy,
                peers = manifest.peers.len(),
                "multi-node cluster declared — heartbeat transport will fan out, but \
                 log replication is not yet applied (see raft_transport docs)."
            );
        }
        let local_id = manifest.local_node_id.unwrap_or(1);
        let local_url = format!("https://{}", manifest.advertise_address);
        let peer_registry = Arc::new(PeerRegistry::new(local_id, local_url));
        // Collect member ids for the Raft cluster (includes local).
        let mut member_ids: Vec<u64> = vec![local_id];
        for p in &manifest.peers {
            if let Some((id_str, addr)) = parse_peer_entry(p) {
                if let Ok(id) = id_str.parse::<u64>() {
                    peer_registry.add_peer(Peer {
                        id,
                        url: ensure_https(&addr),
                    });
                    if !member_ids.contains(&id) {
                        member_ids.push(id);
                    }
                }
            }
        }
        member_ids.sort();
        let raft_core =
            RaftCore::load_or_init(local_id, member_ids, &dd, std::time::Instant::now())
                .context("raft core init")?;
        let of_raft = (!manifest.peers.is_empty()).then_some(&raft_core.numbers);
        let numbers =
            metrics::cluster::Cluster::new(&dd, of_raft, peer_registry.clone(), &etcd_store);
        let raft = RaftHandle {
            core: Arc::new(tokio::sync::Mutex::new(raft_core)),
            registry: peer_registry.clone(),
        };
        Ok(Some(Self {
            manifest,
            data_dir: dd,
            etcd_store,
            etcd_found,
            etcd_log: Arc::default(),
            apiserver_store,
            bootstrap_tokens,
            authority,
            ca_key_pem,
            peer_registry,
            raft,
            numbers,
        }))
    }

    /// Opens the TLS listeners of etcd and of the apiserver and starts what
    /// runs beside them. Returns where they are; nothing is open on an error.
    pub async fn open_ports(mut self) -> Result<Ports> {
        let tls =
            |name, without| cluster_tls::server(&self.data_dir, name, &self.authority, without);
        // etcd is like one with `--client-cert-auth`. At the apiserver a new
        // node has no certificate yet, and neither has who looks after its
        // health.
        let etcd_tls = cluster_tls::with_http2(&tls("etcd", WithoutCertificate::Refused)?);
        let api_tls = tls("apiserver", WithoutCertificate::Nobody)?;
        let to_peers = self.client_for_peers()?;

        let advertise_ip = parse_listen_ip(&self.manifest.advertise_address);
        // Apiserver binds on the advertise_address's port.
        let advertise_port =
            parse_advertise_port(&self.manifest.advertise_address).unwrap_or(APISERVER_PORT);
        let etcd = listen(SocketAddr::new(advertise_ip, etcd_port(advertise_port)))?;
        let api = listen(SocketAddr::new(advertise_ip, advertise_port))?;
        let ports = Ports {
            apiserver: api.local_addr()?,
            etcd: etcd.local_addr()?,
        };

        let local = self.peer_registry.local_id;
        self.etcd_store
            .set_members(self.members_of_etcd(ports.etcd), local);

        // From here on every change of etcd is on the disk before its answer.
        // Whoever has the ports is the only one who writes these files.
        // It has the snapshot from before in it, which nobody needs any more.
        let found = std::mem::take(&mut self.etcd_found);
        let etcd_log = EtcdLog::open(
            &self.data_dir,
            self.etcd_store.clone(),
            found,
            self.numbers.logs.etcd.clone(),
        )
        .await?;
        let _ = self.etcd_log.set(etcd_log.clone());
        // The keys of a lease go when its time is over. One node of several
        // that did it would have other keys than the rest.
        if self.manifest.peers.is_empty() {
            cave_etcd::store::start_background_tasks(self.etcd_store.clone());
        }

        // Multi-node mode: install a RaftBridge so write handlers
        // propose-and-wait through the Raft core. Single-node mode
        // (empty peer list) keeps the direct-apply path. The bridge
        // shares an `ApplyNotifier` with the apply daemon so writes
        // observe their entry land before responding.
        let raft_bridge: Option<cave_etcd::raft_bridge::SharedRaftBridge> =
            if self.manifest.peers.is_empty() {
                None
            } else {
                let notifier = crate::raft_apply::ApplyNotifier::new();
                // Spawn the apply daemon — drains
                // `take_committed_entries` and writes into the local
                // KvStore + ResourceStore. The notifier publishes each
                // applied index so `propose_and_wait` unblocks.
                let targets = std::sync::Arc::new(crate::raft_apply::ApplyTargets {
                    kv: self.etcd_store.clone(),
                    resources: self.apiserver_store.clone(),
                });
                let metrics = std::sync::Arc::new(crate::raft_apply::ApplyMetrics::default());
                let source: std::sync::Arc<dyn crate::raft_apply::CommittedEntrySource> =
                    std::sync::Arc::new(crate::raft_apply::RaftCoreSource {
                        core: self.raft.core.clone(),
                    });
                let (_apply_shutdown_tx, apply_shutdown_rx) = tokio::sync::watch::channel(false);
                let notifier_for_loop = notifier.clone();
                tokio::spawn(async move {
                    crate::raft_apply::run_apply_loop_with_notifier(
                        source,
                        targets,
                        metrics,
                        Some(notifier_for_loop),
                        apply_shutdown_rx,
                        std::time::Duration::from_millis(50),
                    )
                    .await;
                });
                let bridge = crate::raft_apply::RaftBridgeImpl::new(
                    self.raft.core.clone(),
                    notifier,
                    self.peer_registry.clone(),
                );
                info!(
                    peers = self.manifest.peers.len(),
                    "raft bridge mounted — etcd writes will propose through Raft"
                );
                Some(std::sync::Arc::new(bridge) as cave_etcd::raft_bridge::SharedRaftBridge)
            };
        // Background: apiserver WAL writer — appends the ResourceStore's
        // Added/Modified/Deleted events to disk with fsync, as JSON-encoded
        // payloads.
        let api_wal_path = self.data_dir.join("apiserver/wal.log");
        let api_wal_rx = self.apiserver_store.subscribe();
        let numbers = self.numbers.logs.apiserver.clone();
        tokio::spawn(async move {
            let writer = apiserver_persist::run_wal_writer(api_wal_path, api_wal_rx, numbers);
            if let Err(e) = writer.await {
                warn!(error = %e, "apiserver WAL writer task ended");
            }
        });

        // Background: a snapshot of the apiserver's store every 60s. The one of
        // etcd is up to its log.
        let api_snap_dd = self.data_dir.clone();
        let api_store_for_snapshot = self.apiserver_store.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(tokio::time::Duration::from_secs(60));
            tick.tick().await;
            loop {
                tick.tick().await;
                if let Err(e) =
                    apiserver_persist::persist_snapshot(&api_snap_dd, &api_store_for_snapshot).await
                {
                    warn!(error = %e, "periodic apiserver snapshot failed");
                }
            }
        });

        // Background: Raft heartbeat + election timer. Heartbeats run
        // on every node that can show the others who it is (1s tick) — a
        // single-node cluster just has no peers to send them to. The election
        // timer is a no-op until peers exist.
        if let Some(client) = to_peers.clone() {
            tokio::spawn(heartbeat_loop(self.peer_registry.clone(), client));
        }
        let registry_for_elect = self.peer_registry.clone();
        tokio::spawn(async move {
            // 2500ms election timeout: long enough that one missed
            // heartbeat doesn't trigger a spurious term bump.
            if let Err(e) = election_timer_loop(registry_for_elect, 2500).await {
                warn!(error = %e, "raft election timer ended");
            }
        });

        // Raft consensus driver — ticks RaftCore every 50 ms, fans out
        // RequestVote / AppendEntries RPCs to peers, routes replies back.
        // Single-node clusters skip the driver entirely (no peers to talk
        // to); multi-node spawns it.
        if let (Some(client), false) = (to_peers, self.manifest.peers.is_empty()) {
            let raft_handle = self.raft.clone();
            tokio::spawn(async move {
                if let Err(e) = raft_driver::run_driver(raft_handle, client).await {
                    warn!(error = %e, "raft consensus driver ended");
                }
            });
        }

        // Last, so that the logs above hear of everything that comes in.
        let etcd_routes = self.routes_of_etcd(raft_bridge);
        let etcd_routes = etcd_files::keeping(etcd_routes, self.etcd_store.clone(), etcd_log);
        let etcd_routes = cluster_access::etcd(etcd_routes, &self.manifest.cluster_name);
        let access = Access::new(self.apiserver_store.clone());
        let api_routes = cluster_access::apiserver(self.routes_of_the_apiserver(), access);
        serve("cave-etcd", etcd, etcd_tls, Http2::OF_ETCD, etcd_routes)?;
        serve(
            "cave-apiserver",
            api,
            api_tls,
            Http2::OF_THE_APISERVER,
            api_routes,
        )?;
        Ok(ports)
    }

    /// The members of etcd, with the addresses its clients find them at. The
    /// port of this one can have been chosen by the system.
    fn members_of_etcd(&self, own: SocketAddr) -> Vec<cave_etcd::models::Member> {
        let member = |id, address: &str, port| {
            let peer_url = ensure_https(address);
            let host = peer_url
                .rsplit_once(':')
                .map_or(&*peer_url, |(host, _)| host);
            cave_etcd::models::Member {
                id,
                name: format!("node-{id}"),
                client_urls: vec![format!("{host}:{port}")],
                peer_urls: vec![peer_url],
                is_learner: false,
            }
        };
        let local = &self.manifest.advertise_address;
        let mut members = vec![member(self.peer_registry.local_id, local, own.port())];
        for peer in &self.manifest.peers {
            let Some((id, address)) = parse_peer_entry(peer) else {
                continue;
            };
            let port = parse_advertise_port(&address).unwrap_or(APISERVER_PORT);
            match id.parse() {
                Ok(id) if members.iter().all(|m| m.id != id) => {
                    members.push(member(id, &address, etcd_port(port)));
                }
                _ => {}
            }
        }
        members
    }

    /// The routes on port 2379. `cluster_access` stands in front of them.
    pub(crate) fn routes_of_etcd(
        &self,
        bridge: Option<cave_etcd::raft_bridge::SharedRaftBridge>,
    ) -> Router {
        etcd_router_with_bridge(self.etcd_store.clone(), bridge)
            .merge(self.numbers.page_of_etcd().router())
    }

    /// The routes on port 6443. `cluster_access` stands in front of them.
    pub(crate) fn routes_of_the_apiserver(&self) -> Router {
        apiserver_router(
            self.apiserver_store.clone(),
            self.bootstrap_tokens.clone(),
            self.authority.pem.clone(),
            self.ca_key_pem.clone(),
            self.peer_registry.clone(),
        )
        // Mount the Raft-consensus routes (RPC + leader-info + propose).
        // They live on the same TLS listener so a peer's CA-pinned reqwest
        // client reaches them without a separate trust store.
        .merge(crate::raft_driver::router(self.raft.clone()))
    }

    /// What this node talks to the others with. A cluster of one node can do
    /// without: it has nobody to talk to.
    fn client_for_peers(&self) -> Result<Option<reqwest::Client>> {
        let number = self.peer_registry.local_id;
        match cluster::client_for_peers(&self.data_dir, &self.authority, number) {
            Ok(client) => Ok(Some(client)),
            Err(e) if self.manifest.peers.is_empty() => {
                info!(reason = format!("{e:#}"), "no certificate for other nodes");
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }

    /// Flush a final snapshot of both stores to disk. Called from the
    /// SIGINT handler so a clean Ctrl-C produces a deterministic on-disk
    /// state without waiting for the next periodic tick.
    pub async fn shutdown_persist(&self) -> Result<()> {
        match self.etcd_log.get() {
            Some(log) => log.snapshot().await?,
            None => persist_etcd_snapshot(&self.data_dir, &self.etcd_store).await?,
        }
        apiserver_persist::persist_snapshot(&self.data_dir, &self.apiserver_store).await?;
        Ok(())
    }
}

/// Parse a `cluster.json::peers` entry of the form `"<id>:<host:port>"` or
/// `"<id>:https://<host:port>"`. Returns `(id_str, address)` or `None` if
/// malformed.
fn parse_peer_entry(s: &str) -> Option<(String, String)> {
    let s = s.trim();
    if let Some((id, rest)) = s.split_once(':') {
        let rest = rest.trim();
        if rest.is_empty() {
            return None;
        }
        Some((id.trim().to_string(), rest.to_string()))
    } else {
        None
    }
}

fn ensure_https(s: &str) -> String {
    if s.starts_with("http://") || s.starts_with("https://") {
        s.to_string()
    } else {
        format!("https://{}", s)
    }
}

fn parse_advertise_port(advertise: &str) -> Option<u16> {
    advertise.rsplit(':').next().and_then(|p| p.parse().ok())
}

/// The port of etcd on a node whose apiserver has `port`: 4064 below it, so that
/// a single-host 3-node smoke test fits without colliding on 2379. The default
/// (6443 → 2379) keeps single-node operators unchanged. For 0 the system picks
/// both.
pub fn etcd_port(port: u16) -> u16 {
    match port {
        0 => 0,
        port => port
            .checked_sub(APISERVER_PORT - ETCD_PORT)
            .unwrap_or(ETCD_PORT),
    }
}

fn parse_listen_ip(advertise: &str) -> std::net::IpAddr {
    advertise
        .split(':')
        .next()
        .and_then(|h| h.parse().ok())
        .unwrap_or(std::net::IpAddr::V4(std::net::Ipv4Addr::new(127, 0, 0, 1)))
}

/// Where the two listeners are.
#[derive(Debug, Clone, Copy)]
pub struct Ports {
    pub apiserver: SocketAddr,
    pub etcd: SocketAddr,
}

impl Ports {
    /// The apiserver as its certificate names it, with the port it has.
    pub fn address(&self, manifest: &ClusterManifest) -> String {
        let host = manifest.advertise_address.rsplit_once(':');
        let host = host.map_or(&*manifest.advertise_address, |(host, _)| host);
        format!("{host}:{}", self.apiserver.port())
    }
}

fn listen(address: SocketAddr) -> Result<TcpListener> {
    TcpListener::bind(address).with_context(|| format!("cannot listen on {address}"))
}

/// How a port speaks HTTP/2.
struct Http2 {
    /// How many streams a connection has at a time.
    streams: u32,
    /// Asks a client whether it is there, so often, and lets it go when it does
    /// not answer for so long.
    ping: (Duration, Duration),
}

impl Http2 {
    /// etcd waits for two hours before it asks (`--grpc-keepalive-interval`);
    /// its clients do so more often themselves. The time for the answer is that
    /// of etcd.
    const PING: (Duration, Duration) = match cfg!(test) {
        true => (Duration::from_secs(1), Duration::from_secs(5)),
        false => (Duration::from_secs(60), Duration::from_secs(20)),
    };

    /// As in etcd, every watch of a client can be a stream of its own.
    const OF_ETCD: Self = Self {
        streams: u32::MAX,
        ping: Self::PING,
    };

    const OF_THE_APISERVER: Self = Self {
        streams: 200,
        ping: Self::PING,
    };
}

/// Serves `routes` on `listener` for as long as the process runs, to those whom
/// the TLS side lets in.
fn serve(
    name: &'static str,
    listener: TcpListener,
    tls: RustlsConfig,
    http2: Http2,
    routes: Router,
) -> Result<()> {
    info!(addr = %listener.local_addr()?, "{name} TLS listener starting");
    let mut server = axum_server::from_tcp(listener).acceptor(Doorkeeper::new(tls, NOBODYS_TIME));
    let mut builder = server.http_builder().http2();
    let (interval, answer) = http2.ping;
    builder
        .max_concurrent_streams(http2.streams)
        .timer(TokioTimer::new())
        .keep_alive_interval(interval)
        .keep_alive_timeout(answer);
    tokio::spawn(async move {
        if let Err(e) = server.serve(routes.into_make_service()).await {
            error!(error = %e, "{name} TLS listener ended");
        }
    });
    Ok(())
}

// ---------------------------------------------------------------------------
// Persistence
// ---------------------------------------------------------------------------

pub async fn persist_etcd_snapshot(
    data_dir: &Path,
    store: &cave_etcd::store::KvStore,
) -> Result<()> {
    let snap_path = data_dir.join("etcd/snapshot.bin");
    // cluster_id 0 is a placeholder — single-node MVP doesn't run Raft yet.
    let save = || Ok(cave_etcd::snap_db::save_from_store(store, 0));
    let bytes = cluster_files::replace(&snap_path, save).await?;
    info!(bytes, path = %snap_path.display(), "cave-etcd snapshot persisted");
    Ok(())
}

async fn load_bootstrap_tokens(data_dir: &Path) -> Result<Vec<String>> {
    let path = data_dir.join(cluster_files::TOKENS);
    if !path.exists() {
        return Ok(Vec::new());
    }
    let failed = || format!("cannot read {}", path.display());
    let raw = fs::read_to_string(&path).await.with_context(failed)?;
    let parsed: BootstrapTokenFile = serde_json::from_str(&raw).with_context(failed)?;
    Ok(parsed.tokens.into_iter().map(|t| t.token).collect())
}

/// A token with fewer characters is none. `init` makes them with 32.
const SHORTEST_TOKEN: usize = 16;

/// The tokens for new nodes: what it takes to recognize one, and not the tokens
/// themselves.
pub struct JoinTokens {
    key: hmac::Key,
    tags: Vec<hmac::Tag>,
}

impl JoinTokens {
    pub fn new(tokens: impl IntoIterator<Item = String>) -> Self {
        let key = hmac::Key::generate(hmac::HMAC_SHA256, &SystemRandom::new())
            .expect("the system has random numbers");
        let tokens = tokens.into_iter().filter(|t| t.len() >= SHORTEST_TOKEN);
        let tags = tokens.map(|t| hmac::sign(&key, t.as_bytes())).collect();
        Self { key, tags }
    }

    /// Whether `given` is one of them. The time this takes says nothing about
    /// how much of it is right or which one it is: it is compared with all of
    /// them, and `hmac::verify` takes as long wherever two differ.
    pub fn have(&self, given: &str) -> bool {
        let same = |tag: &hmac::Tag| hmac::verify(&self.key, given.as_bytes(), tag.as_ref());
        self.tags
            .iter()
            .fold(false, |found, tag| same(tag).is_ok() | found)
    }
}

#[derive(Serialize, Deserialize)]
pub struct BootstrapTokenFile {
    pub tokens: Vec<BootstrapTokenEntry>,
}

#[derive(Serialize, Deserialize)]
pub struct BootstrapTokenEntry {
    pub token: String,
    pub created_at: String,
}

// ---------------------------------------------------------------------------
// Listener routers
// ---------------------------------------------------------------------------

fn etcd_router(state: Arc<cave_etcd::store::KvStore>) -> Router {
    cave_etcd::router(state).route("/healthz", get(|| async { "ok\n" }))
}

/// Variant that mounts the etcd router with an optional `RaftBridge`.
/// `Some(bridge)` is used in multi-node mode so writes propose
/// through Raft before responding; `None` keeps the single-node
/// direct-apply behaviour.
fn etcd_router_with_bridge(
    state: Arc<cave_etcd::store::KvStore>,
    bridge: Option<cave_etcd::raft_bridge::SharedRaftBridge>,
) -> Router {
    cave_etcd::router_with_bridge(state, bridge).route("/healthz", get(|| async { "ok\n" }))
}

#[derive(Clone)]
struct ApiserverListenerState {
    resources: Arc<cave_apiserver::store::ResourceStore>,
    bootstrap_tokens: Arc<JoinTokens>,
    ca_cert_pem: Arc<String>,
    ca_key_pem: Arc<String>,
    csrs: Arc<dashmap::DashMap<String, CsrRecord>>,
}

impl ApiserverListenerState {
    /// Every token that is none gets this answer, before anything else in the
    /// request is looked at.
    fn checks(&self, token: &str) -> Result<(), (StatusCode, String)> {
        match self.bootstrap_tokens.have(token) {
            true => Ok(()),
            false => Err((StatusCode::UNAUTHORIZED, "invalid bootstrap token".into())),
        }
    }
}

#[derive(Clone, Serialize)]
pub struct CsrRecord {
    pub name: String,
    pub node_name: String,
    pub usage: String,
    pub status: String, // "Approved" | "Denied"
    pub certificate: Option<String>,
    pub created_at: String,
}

fn apiserver_router(
    resources: Arc<cave_apiserver::store::ResourceStore>,
    bootstrap_tokens: Vec<String>,
    ca_cert_pem: String,
    ca_key_pem: String,
    peer_registry: Arc<PeerRegistry>,
) -> Router {
    let listener_state = ApiserverListenerState {
        resources: resources.clone(),
        bootstrap_tokens: Arc::new(JoinTokens::new(bootstrap_tokens)),
        ca_cert_pem: Arc::new(ca_cert_pem),
        ca_key_pem: Arc::new(ca_key_pem),
        csrs: Arc::new(dashmap::DashMap::new()),
    };

    // cave-apiserver already mounts `/healthz` and `/readyz` — only add
    // `/livez` and the bootstrap-/CSR-related endpoints here.
    cave_apiserver::router(resources)
        .route("/livez", get(healthz))
        .route(
            "/api/v1/bootstrap/ca",
            get(bootstrap_ca).with_state(listener_state.clone()),
        )
        .route(
            "/api/v1/bootstrap/join",
            post(bootstrap_join).with_state(listener_state.clone()),
        )
        .route(
            "/api/v1/certificatesigningrequests",
            post(submit_csr).with_state(listener_state.clone()),
        )
        .route(
            "/api/v1/certificatesigningrequests/{name}",
            get(get_csr).with_state(listener_state),
        )
        // ── multi-node Raft transport (heartbeat + member registry only) ──
        .route(
            "/raft/message",
            post(handle_raft_message).with_state(RaftListenerState {
                registry: peer_registry.clone(),
            }),
        )
        .route(
            "/api/v1/cluster/members",
            get(handle_members).with_state(RaftListenerState {
                registry: peer_registry,
            }),
        )
}

async fn healthz() -> &'static str {
    "ok"
}

#[derive(Deserialize)]
pub struct BootstrapJoinRequest {
    pub token: String,
    pub node_name: String,
}

#[derive(Serialize)]
pub struct BootstrapJoinResponse {
    pub status: String,
    pub node_name: String,
    pub message: String,
}

async fn bootstrap_join(
    State(state): State<ApiserverListenerState>,
    Json(req): Json<BootstrapJoinRequest>,
) -> Result<Json<BootstrapJoinResponse>, (StatusCode, String)> {
    state.checks(&req.token)?;
    if !is_node_name(&req.node_name) {
        return Err((StatusCode::BAD_REQUEST, NO_NODE_NAME.into()));
    }
    // MVP: register the node via the resource store. A real implementation
    // would mint a per-node TLS leaf from the cluster CA here; today we
    // accept the token and return success so the worker can keep going.
    let node = cave_apiserver::resources::Resource::Node(cave_apiserver::resources::Node {
        api_version: "v1".into(),
        kind: "Node".into(),
        metadata: cave_apiserver::resources::ObjectMeta::new(&req.node_name, ""),
        spec: cave_apiserver::resources::NodeSpec::default(),
        status: cave_apiserver::resources::NodeStatus::default(),
    });
    let _ = state.resources.create(node);
    info!(node = %req.node_name, "bootstrap-token accepted");
    Ok(Json(BootstrapJoinResponse {
        status: "accepted".into(),
        node_name: req.node_name,
        message: "node registered; submit a CSR to /api/v1/certificatesigningrequests for a kubelet leaf cert".into(),
    }))
}

// ── CA distribution ────────────────────────────────────────────────────────

async fn bootstrap_ca(
    State(state): State<ApiserverListenerState>,
) -> Result<
    (
        StatusCode,
        [(axum::http::HeaderName, &'static str); 1],
        String,
    ),
    (StatusCode, String),
> {
    if state.ca_cert_pem.is_empty() {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "cluster CA not loaded — `cluster init` did not write pki/ca.crt".into(),
        ));
    }
    Ok((
        StatusCode::OK,
        [(axum::http::header::CONTENT_TYPE, "application/x-pem-file")],
        (*state.ca_cert_pem).clone(),
    ))
}

// ── CSR controller ─────────────────────────────────────────────────────────

#[derive(Deserialize)]
pub struct CsrRequest {
    pub token: String,
    pub node_name: String,
    pub csr_pem: String,
    pub usage: String, // "kubelet-client" — currently the only accepted usage
}

#[derive(Serialize)]
pub struct CsrResponse {
    pub name: String,
    pub status: String,
    pub certificate: String,
    pub ca: String,
}

async fn submit_csr(
    State(state): State<ApiserverListenerState>,
    Json(req): Json<CsrRequest>,
) -> Result<Json<CsrResponse>, (StatusCode, String)> {
    state.checks(&req.token)?;
    if !is_node_name(&req.node_name) {
        return Err((StatusCode::BAD_REQUEST, NO_NODE_NAME.into()));
    }
    if req.usage != "kubelet-client" {
        return Err((
            StatusCode::BAD_REQUEST,
            format!(
                "usage `{}` not supported (only `kubelet-client`)",
                req.usage
            ),
        ));
    }
    if state.ca_cert_pem.is_empty() || state.ca_key_pem.is_empty() {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "cluster CA not loaded — cannot sign CSRs".into(),
        ));
    }
    let signed_pem = sign_kubelet_csr(
        &state.ca_cert_pem,
        &state.ca_key_pem,
        &req.csr_pem,
        &req.node_name,
    )
    .map_err(|e| (StatusCode::BAD_REQUEST, format!("sign CSR: {e}")))?;

    let csr_name = format!("csr-{}-{}", req.node_name, uuid::Uuid::new_v4().simple());
    let record = CsrRecord {
        name: csr_name.clone(),
        node_name: req.node_name.clone(),
        usage: req.usage.clone(),
        status: "Approved".into(),
        certificate: Some(signed_pem.clone()),
        created_at: time::OffsetDateTime::now_utc()
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_default(),
    };
    state.csrs.insert(csr_name.clone(), record);
    info!(node = %req.node_name, csr = %csr_name, "CSR auto-approved + signed");
    Ok(Json(CsrResponse {
        name: csr_name,
        status: "Approved".into(),
        certificate: signed_pem,
        ca: (*state.ca_cert_pem).clone(),
    }))
}

async fn get_csr(
    State(state): State<ApiserverListenerState>,
    axum::extract::Path(name): axum::extract::Path<String>,
) -> Result<Json<CsrRecord>, (StatusCode, String)> {
    state
        .csrs
        .get(&name)
        .map(|r| Json(r.value().clone()))
        .ok_or((StatusCode::NOT_FOUND, format!("csr `{}` not found", name)))
}

/// Signs the key in a PEM CSR with the cluster CA, for the node `node_name`,
/// and returns the leaf cert PEM.
///
/// Nothing but the key is taken over from the request, whose signature proves
/// that the worker has it. The certificate says `system:node:<node_name>` in
/// the group `system:nodes`, is for a client, and names no host: with a name in
/// it or for a server it would pass for one of the ports of the cluster.
/// Upstream: `pkg/apis/certificates/helpers.go::ValidateKubeletClientCSR`,
/// which refuses a request that wants more.
pub fn sign_kubelet_csr(
    ca_cert_pem: &str,
    ca_key_pem: &str,
    csr_pem: &str,
    node_name: &str,
) -> Result<String> {
    use rcgen::{CertificateParams, CertificateSigningRequestParams, KeyPair};

    let ca_kp = KeyPair::from_pem(ca_key_pem).context("parse CA private key")?;
    let ca_params = CertificateParams::from_ca_cert_pem(ca_cert_pem)
        .context("parse CA cert as rcgen params")?;
    let ca_cert = ca_params
        .self_signed(&ca_kp)
        .context("reconstruct rcgen::Certificate from CA params")?;

    let requested = CertificateSigningRequestParams::from_pem(csr_pem).context("parse CSR PEM")?;
    let user = format!("system:node:{node_name}");
    let signed = cluster::client_certificate(&user, NODES)
        .signed_by(&requested.public_key, &ca_cert, &ca_kp)
        .context("CA sign of kubelet CSR")?;
    Ok(signed.pem())
}

/// Whether a node can have this name: what Kubernetes takes as one, a DNS name
/// in lower case (`apimachinery/pkg/util/validation::IsDNS1123Subdomain`).
pub fn is_node_name(name: &str) -> bool {
    let word = |c: u8| c.is_ascii_lowercase() || c.is_ascii_digit();
    let part = |part: &str| match part.as_bytes() {
        [] => false,
        bytes => {
            word(bytes[0])
                && word(bytes[bytes.len() - 1])
                && bytes.iter().all(|c| word(*c) || *c == b'-')
        }
    };
    name.len() <= 253 && name.split('.').all(part)
}

const NO_NODE_NAME: &str =
    "node_name has to be a DNS name in lower case: letters, digits, `-` and `.`";

// ---------------------------------------------------------------------------
// apiserver persistence (snapshot + WAL, mirrors the cave-etcd pattern)
// ---------------------------------------------------------------------------

mod apiserver_persist {
    //! Persist the cave-apiserver `ResourceStore` to disk so K8s resources
    //! survive process restarts (kill -9 included).
    //!
    //! Layout under `<data_dir>/apiserver/`:
    //! * `snapshot.json` — atomic write of `ResourceStore::snapshot()`:
    //!   the objects, the version of the last change in them, and the highest
    //!   version that is used up. Written at every start and every 60s. Before
    //!   the store gave versions this was the array of the objects alone; such
    //!   a file is still read.
    //! * `wal.log` — append-only frame of every Added/Modified/Deleted
    //!   watch event, over all runs of the process. Fsync'd per record. The
    //!   object in it carries the version of the change.
    //!
    //! A restart puts the snapshot back and repeats the records with a higher
    //! version than the snapshot has. After a snapshot that does not say its
    //! version it repeats the whole log in its order, which ends in the state
    //! of the last record of every object. The log can lack changes that such a
    //! snapshot has: an object in a state that no record of it has stays, if
    //! nothing in the log is known to be newer. The snapshot stays as
    //! `snapshot.json.kept-1` if anything in it is different afterwards, and
    //! what is cut off the end of a log as `wal.log.cut-1`.
    //!
    //! Versions go on above every version that was given before, whether it
    //! reached the disk or not: see [`VERSIONS_OF_A_RUN`].
    //!
    //! Trade-off: the WAL grows unbounded between snapshots; a manual
    //! `wal.log` rotation is the operator's escape hatch if disk
    //! pressure becomes a problem. Matches the cave-etcd WAL policy in
    //! the same crate today.
    //!
    //! Record framing (little-endian):
    //! ```text
    //! u32 record_len    (covers everything after this field)
    //! u8  op_type       (0 = Added | 1 = Modified | 2 = Deleted)
    //! u32 payload_len
    //! payload bytes     (JSON-encoded Resource)
    //! ```

    use crate::cluster_files::{self, Begins};
    use crate::metrics::disk::Log;
    use anyhow::{Context, Result};
    use cave_apiserver::resources::Resource;
    use cave_apiserver::store::{ResourceStore, Snapshot, WatchEvent, WatchEventType};
    use cave_kernel::eventbus::EventBusError;
    use serde_json::Value;
    use std::collections::{BTreeMap, HashMap};
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::Instant;
    use tokio::fs::OpenOptions;
    use tokio::io::AsyncWriteExt;
    use tracing::{debug, info, warn};

    const OP_ADDED: u8 = 0;
    const OP_MODIFIED: u8 = 1;
    const OP_DELETED: u8 = 2;

    /// How far a start goes above the highest version on the disk, and notes
    /// that there before it gives one.
    ///
    /// The log is written behind the store: a version that was given right
    /// before a sudden end may be in no file, while a client has seen it. A
    /// run that has noted `n` gives versions above `n`; the next one starts
    /// from `n` at least and leaves this many out, so it is above all of them,
    /// as long as a run does not make more changes than this between two
    /// snapshots.
    const VERSIONS_OF_A_RUN: u64 = 1_000_000;

    /// Restore an apiserver store from `<data_dir>/apiserver/snapshot.json`
    /// + WAL replay. Returns a fresh empty store when nothing is on disk.
    /// Writes a snapshot before it returns, which has the version that this
    /// run starts from.
    pub async fn restore(data_dir: &Path) -> Result<Arc<ResourceStore>> {
        let store = Arc::new(ResourceStore::new());
        let dir = data_dir.join("apiserver");
        let snap_path = dir.join("snapshot.json");
        let wal_path = dir.join("wal.log");
        let mut without_a_version = None;

        if snap_path.exists() {
            let bytes = tokio::fs::read(&snap_path)
                .await
                .with_context(|| format!("read {}", snap_path.display()))?;
            if !bytes.is_empty() {
                // The start does not go on with less than there was.
                let snapshot = Snapshot::from_json(&bytes);
                let failed = || cluster_files::unreadable(&snap_path, &wal_path);
                let snapshot = snapshot.with_context(failed)?;
                info!(
                    count = snapshot.items.len(),
                    resource_version = snapshot.resource_version,
                    bytes = bytes.len(),
                    "apiserver snapshot restored"
                );
                if snapshot.resource_version == 0 {
                    without_a_version = Some((bytes, snapshot.items.clone()));
                }
                store.restore_snapshot(snapshot);
            }
        }

        if wal_path.exists() {
            let bytes = tokio::fs::read(&wal_path)
                .await
                .with_context(|| format!("read {}", wal_path.display()))?;
            let replayed = replay_into(&bytes, &store);
            if replayed > 0 {
                info!(replayed, wal_bytes = bytes.len(), "apiserver WAL replayed");
            }
            if let Some((snapshot, saved)) = without_a_version {
                let changes: Vec<WatchEvent> = read(&bytes).0.map(|(_, change)| change).collect();
                let stays = known_to_the_snapshot(&saved, &changes);
                if !stays.is_empty() {
                    warn!(
                        objects = stays.len(),
                        "the log of the apiserver lacks changes; these objects are as in the \
                         snapshot, also one that was deleted right before the end"
                    );
                }
                for object in stays {
                    store.restore_object(object.clone());
                }
                let different = different(&saved, &store.list_all());
                if different > 0 {
                    let kept = cluster_files::keep(&snap_path, "kept", &snapshot).await?;
                    warn!(
                        objects = different,
                        kept = %kept.display(),
                        "the whole log of the apiserver was repeated over a snapshot, and some \
                         objects are different from what they were in it; it is kept"
                    );
                }
            }
        }
        store.skip_versions(VERSIONS_OF_A_RUN);
        if let Err(e) = persist_snapshot(data_dir, &store).await {
            warn!(
                error = %e,
                "apiserver snapshot failed at the start — if none can be written until the \
                 end, the next start gives the versions of this run again"
            );
        }
        Ok(store)
    }

    /// Drive the WAL writer task. Returns when the broadcast subscription
    /// closes. Spawned by `ClusterRuntime::spawn_listeners`.
    pub async fn run_wal_writer(
        wal_path: PathBuf,
        mut rx: cave_kernel::eventbus::Subscription<WatchEvent>,
        numbers: Log,
    ) -> Result<()> {
        let mut file = match open_wal(&wal_path).await {
            Ok(file) => file,
            Err(e) => {
                let error = format!("{e:#}");
                warn!(error, "the log of the apiserver is not written in this run");
                loop {
                    match rx.recv().await {
                        Ok(_) => _ = numbers.failures.inc(),
                        Err(EventBusError::Lagged(n)) => _ = numbers.failures.inc_by(n),
                        Err(_) => return Err(e),
                    }
                }
            }
        };
        loop {
            // cave_kernel::eventbus::Subscription wraps tokio broadcast.
            match rx.recv().await {
                Ok(ev) => {
                    let bytes = match encode_record(&ev) {
                        Ok(b) => b,
                        Err(e) => {
                            warn!(error = %e, "apiserver WAL encode failed");
                            continue;
                        }
                    };
                    let begun = Instant::now();
                    if let Err(e) = file.write_all(&bytes).await {
                        numbers.failures.inc();
                        warn!(error = %e, "apiserver WAL write failed");
                        continue;
                    }
                    match file.sync_data().await {
                        Ok(()) => numbers.sync.observe(begun.elapsed().as_secs_f64()),
                        Err(e) => {
                            numbers.failures.inc();
                            warn!(error = %e, "apiserver WAL fsync failed");
                        }
                    }
                }
                Err(EventBusError::Lagged(n)) => {
                    numbers.failures.inc_by(n);
                    warn!(skipped = n, "apiserver WAL subscriber lagged");
                }
                Err(EventBusError::Closed) => {
                    debug!("apiserver WAL writer: broadcast closed");
                    return Ok(());
                }
                Err(EventBusError::NoSubscribers) => {
                    debug!("apiserver WAL writer: no subscribers");
                    return Ok(());
                }
            }
        }
    }

    /// The log at its end, behind the last whole record.
    async fn open_wal(wal_path: &Path) -> Result<tokio::fs::File> {
        if let Some(parent) = wal_path.parent() {
            tokio::fs::create_dir_all(parent).await.ok();
        }
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(wal_path)
            .await
            .with_context(|| format!("open apiserver WAL {}", wal_path.display()))?;
        let log = tokio::fs::read(wal_path).await?;
        let whole = cluster_files::records(&log, what_is).whole as u64;
        drop(log);
        if let Err(e) = cluster_files::cut(wal_path, &file, whole).await {
            // The disk can be full. What comes behind a part can be read, too.
            warn!(error = %format!("{e:#}"), "the log of the apiserver goes on behind a part of a record");
        }
        Ok(file)
    }

    /// Write `<data_dir>/apiserver/snapshot.json` atomically, and return when
    /// it is on the disk.
    pub async fn persist_snapshot(data_dir: &Path, store: &ResourceStore) -> Result<()> {
        let snap_path = data_dir.join("apiserver/snapshot.json");
        let mut written = None;
        let save = || {
            let snapshot = written.insert(store.snapshot());
            serde_json::to_vec(snapshot).context("encode apiserver snapshot")
        };
        let bytes = cluster_files::replace(&snap_path, save).await?;
        let snapshot = written.context("a snapshot was made")?;
        info!(
            count = snapshot.items.len(),
            resource_version = snapshot.resource_version,
            highest_version = snapshot.highest_version,
            bytes,
            path = %snap_path.display(),
            "apiserver snapshot persisted"
        );
        Ok(())
    }

    fn encode_record(ev: &WatchEvent) -> Result<Vec<u8>> {
        let op: u8 = match ev.event_type {
            WatchEventType::Added => OP_ADDED,
            WatchEventType::Modified => OP_MODIFIED,
            WatchEventType::Deleted => OP_DELETED,
        };
        let payload = serde_json::to_vec(&ev.resource).context("encode WatchEvent payload")?;
        let body_len = 1 + 4 + payload.len();
        let mut out = Vec::with_capacity(4 + body_len);
        out.extend_from_slice(&(body_len as u32).to_le_bytes());
        out.push(op);
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&payload);
        Ok(out)
    }

    /// What begins with these bytes. A record that was cut off takes what it lacks
    /// from the next one, and is no JSON then. JSON has no record in it.
    fn what_is(bytes: &[u8]) -> Begins {
        let whole = || {
            let (length, record) = bytes.split_first_chunk()?;
            let length = u32::from_le_bytes(*length) as usize;
            let (op, object) = record.get(..length)?.split_first()?;
            let (object_len, object) = object.split_first_chunk()?;
            let fits =
                *op <= OP_DELETED && object.len() == u32::from_le_bytes(*object_len) as usize;
            let is_json = || serde_json::from_slice::<serde::de::IgnoredAny>(object).is_ok();
            (fits && is_json()).then_some(4 + length)
        };
        whole().map_or(Begins::Something, Begins::Whole)
    }

    fn decode_record(rec: &[u8]) -> Option<(u8, Resource)> {
        let (op, object) = rec.split_first()?;
        let resource: Resource = serde_json::from_slice(object.get(4..)?).ok()?;
        Some((*op, resource))
    }

    /// The changes in a log one by one, with the place where each of them begins,
    /// and where the last bytes end that are in no whole record.
    fn read(log: &[u8]) -> (impl Iterator<Item = (usize, WatchEvent)>, usize) {
        let found = cluster_files::records(log, what_is);
        let changes = found.bodies.into_iter().filter_map(|(at, record)| {
            let Some((op, resource)) = decode_record(record) else {
                warn!(
                    at,
                    "the log of the apiserver has an object that cannot be read"
                );
                return None;
            };
            let event_type = match op {
                OP_ADDED => WatchEventType::Added,
                OP_MODIFIED => WatchEventType::Modified,
                _ => WatchEventType::Deleted,
            };
            let change = WatchEvent {
                event_type,
                resource,
            };
            Some((at, change))
        });
        (changes, found.unread)
    }

    // ── What the log of an older program lacks ────────────────────────────────
    //
    // It lost changes on the way to its log when more than 4096 were waiting, or
    // when the disk was full. Its snapshot has them, and says nothing about the
    // time that it was made at.

    type Name = (String, String, String);

    fn name_of(object: &Resource) -> Name {
        let [kind, namespace, name] = [object.kind(), object.namespace(), object.name()];
        (kind.into(), namespace.into(), name.into())
    }

    /// An object without its version, to compare it.
    fn state_of(object: &Resource) -> Value {
        let mut object = object.clone();
        object.metadata_mut().resource_version = 0;
        serde_json::to_value(object).unwrap_or_default()
    }

    /// The objects in a snapshot that are in a state which no record of them
    /// has, without those that the log has a newer one of.
    fn known_to_the_snapshot<'a>(saved: &'a [Resource], log: &[WatchEvent]) -> Vec<&'a Resource> {
        let mut records: HashMap<Name, Vec<usize>> = HashMap::new();
        for (at, change) in log.iter().enumerate() {
            let of_it = records.entry(name_of(&change.resource)).or_default();
            of_it.push(at);
        }
        // The snapshot was made behind the first record of a state it has, and
        // before the record that follows the last one of it.
        let (mut behind, mut before) = (0, log.len());
        let mut only_there = Vec::new();
        for object in saved {
            let Some(records) = records.get(&name_of(object)) else {
                continue;
            };
            let state = state_of(object);
            let is_it = |at: &usize| {
                let change = &log[*at];
                !matches!(change.event_type, WatchEventType::Deleted)
                    && state_of(&change.resource) == state
            };
            match records.iter().rposition(is_it) {
                Some(last) => {
                    let first = records.iter().copied().find(is_it).unwrap_or_default();
                    behind = behind.max(first);
                    before = before.min(records.get(last + 1).copied().unwrap_or(log.len()));
                }
                None => only_there.push((object, records[records.len() - 1])),
            }
        }
        // They can contradict each other if the log lacks changes, and then
        // nothing says where that was.
        let end = if behind < before { before } else { log.len() };
        only_there.retain(|(_, last)| *last < end);
        only_there.into_iter().map(|(object, _)| object).collect()
    }

    /// How many objects are not the same in both.
    fn different(before: &[Resource], now: &[Resource]) -> usize {
        let states = |objects: &[Resource]| -> BTreeMap<Name, Value> {
            let objects = objects.iter();
            objects.map(|o| (name_of(o), state_of(o))).collect()
        };
        let (before, now) = (states(before), states(now));
        let changed = before.iter().filter(|(name, o)| now.get(*name) != Some(*o));
        let new = now.keys().filter(|name| !before.contains_key(*name));
        changed.count() + new.count()
    }

    /// Repeats every change of a log that the snapshot in `store` does not have.
    /// Idempotent. Returns how many there are.
    fn replay_into(log: &[u8], store: &ResourceStore) -> usize {
        let (changes, unread) = read(log);
        let (mut applied, mut first) = (0, log.len());
        for (at, change) in changes {
            if store.restore_change(change) {
                applied += 1;
                first = first.min(at);
            }
        }
        // It stays in the log. The next start does not need what is around it.
        if unread > first {
            warn!(
                before = unread,
                "the log of the apiserver has something in it that is no whole record: a change \
                 may be missing"
            );
        }
        applied
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use cave_apiserver::resources::{Namespace, ObjectMeta};

        fn ns_resource(name: &str) -> Resource {
            Resource::Namespace(Namespace {
                api_version: "v1".into(),
                kind: "Namespace".into(),
                metadata: ObjectMeta::new(name, ""),
                status: cave_apiserver::resources::NamespaceStatus::default(),
            })
        }

        #[test]
        fn record_encode_decode_roundtrips() {
            let ev = WatchEvent {
                event_type: WatchEventType::Added,
                resource: ns_resource("hello"),
            };
            let bytes = encode_record(&ev).unwrap();
            let body = &bytes[4..];
            let (op, r) = decode_record(body).unwrap();
            assert_eq!(op, OP_ADDED);
            assert_eq!(r.name(), "hello");
            assert_eq!(r.kind(), "Namespace");
        }

        #[test]
        fn replay_is_idempotent() {
            let store = ResourceStore::new();
            let ev = WatchEvent {
                event_type: WatchEventType::Added,
                resource: ns_resource("ns-1"),
            };
            let bytes = encode_record(&ev).unwrap();
            // apply twice
            let n1 = replay_into(&bytes, &store);
            let n2 = replay_into(&bytes, &store);
            assert_eq!(n1, 1);
            assert_eq!(n2, 1);
            // only one row should exist regardless
            assert_eq!(store.count("Namespace"), 1);
        }

        #[test]
        fn replay_applies_delete_after_create() {
            let store = ResourceStore::new();
            let mut buf = encode_record(&WatchEvent {
                event_type: WatchEventType::Added,
                resource: ns_resource("doomed"),
            })
            .unwrap();
            buf.extend(
                encode_record(&WatchEvent {
                    event_type: WatchEventType::Deleted,
                    resource: ns_resource("doomed"),
                })
                .unwrap(),
            );
            replay_into(&buf, &store);
            assert_eq!(store.count("Namespace"), 0);
        }

        #[test]
        fn replay_tolerates_truncated_trailing_record() {
            let store = ResourceStore::new();
            let mut buf = encode_record(&WatchEvent {
                event_type: WatchEventType::Added,
                resource: ns_resource("ok"),
            })
            .unwrap();
            buf.extend(
                encode_record(&WatchEvent {
                    event_type: WatchEventType::Added,
                    resource: ns_resource("partial"),
                })
                .unwrap(),
            );
            buf.pop(); // truncate last byte
            let n = replay_into(&buf, &store);
            assert_eq!(n, 1);
            assert_eq!(store.count("Namespace"), 1);
            // The successful row should be "ok", not "partial"
            assert!(store.get("Namespace", "", "ok").is_ok());
        }

        #[tokio::test]
        async fn snapshot_roundtrips_through_disk() {
            let tmp = tempfile::TempDir::new().unwrap();
            let dd = tmp.path().to_path_buf();
            let store = ResourceStore::new();
            for i in 0..7 {
                store.restore_object(ns_resource(&format!("ns-{i}")));
            }
            persist_snapshot(&dd, &store).await.unwrap();
            assert!(dd.join("apiserver/snapshot.json").is_file());

            // Restore into a fresh store via the public entrypoint.
            let restored = restore(&dd).await.unwrap();
            assert_eq!(restored.count("Namespace"), 7);
            assert!(restored.get("Namespace", "", "ns-3").is_ok());
        }

        // ── Versions over a restart ───────────────────────────────────────

        fn version(resource: &Resource) -> u64 {
            resource.metadata().resource_version
        }

        /// Everything in the store, in one order.
        fn held(store: &ResourceStore) -> serde_json::Value {
            let mut objects = store.list_all();
            objects.sort_by_key(|o| (o.kind().to_string(), o.name().to_string()));
            serde_json::to_value(objects).unwrap()
        }

        /// Runs `work` on a store with the writer of the log behind it, and
        /// returns when the log is complete.
        async fn logged<T>(
            dir: &Path,
            store: ResourceStore,
            work: impl AsyncFn(&ResourceStore) -> T,
        ) -> T {
            let log = run_wal_writer(
                dir.join("apiserver/wal.log"),
                store.subscribe(),
                Log::default(),
            );
            let log = tokio::spawn(log);
            let result = work(&store).await;
            drop(store); // The writer ends when it has written the last event.
            log.await.unwrap().unwrap();
            result
        }

        /// More has changed at once than the writer is told about.
        #[tokio::test]
        async fn a_change_that_is_not_in_the_log_is_counted() {
            let tmp = tempfile::TempDir::new().unwrap();
            let (store, numbers) = (ResourceStore::new(), Log::default());
            let log = tmp.path().join("apiserver/wal.log");
            let writer = run_wal_writer(log.clone(), store.subscribe(), numbers.clone());
            let made = 20_000;
            for number in 0..made {
                store.create(ns_resource(&format!("n{number}"))).unwrap();
            }
            drop(store);
            writer.await.unwrap();
            let log = std::fs::read(log).unwrap();
            let written = crate::cluster_files::records(&log, what_is).bodies.len() as u64;
            assert!(0 < written && written < made, "{written}");
            assert_eq!(numbers.failures.get(), made - written);
        }

        /// Nothing is written in the whole run, and that is not a zero.
        #[tokio::test]
        async fn with_a_log_that_does_not_open_every_change_is_counted() {
            let tmp = tempfile::TempDir::new().unwrap();
            let (store, numbers) = (ResourceStore::new(), Log::default());
            let log = tmp.path().join("apiserver/wal.log");
            std::fs::create_dir_all(&log).unwrap();
            let writer = run_wal_writer(log, store.subscribe(), numbers.clone());
            for number in 0..3 {
                store.create(ns_resource(&format!("n{number}"))).unwrap();
            }
            drop(store);
            assert!(writer.await.is_err());
            assert_eq!(numbers.failures.get(), 3);
        }

        /// A committed entry is a change like any other: the log has it.
        #[tokio::test]
        async fn what_raft_applies_is_there_after_a_restart() {
            use crate::raft_apply::{ApplyMetrics, ApplyTargets, apply_one};
            let tmp = tempfile::TempDir::new().unwrap();
            let targets = ApplyTargets {
                kv: Arc::default(),
                resources: Arc::default(),
            };
            let log = tmp.path().join("apiserver/wal.log");
            let log = tokio::spawn(run_wal_writer(
                log,
                targets.resources.subscribe(),
                Log::default(),
            ));
            for (index, phase) in [(1, "Active"), (2, "Terminating")] {
                let mut resource = serde_json::to_value(ns_resource("applied")).unwrap();
                resource["status"]["phase"] = phase.into();
                let command = crate::raft_command::RaftCommand::ApiserverUpsert { resource };
                let command = command.encode().unwrap();
                let entry = crate::raft_core::LogEntry {
                    term: 1,
                    index,
                    command,
                };
                apply_one(&entry, &targets, &ApplyMetrics::default()).unwrap();
            }
            let before = held(&targets.resources);
            assert_eq!(before[0]["status"]["phase"], "Terminating");
            drop(targets);
            log.await.unwrap().unwrap();

            let restored = restore(tmp.path()).await.unwrap();
            assert_eq!(held(&restored), before);
        }

        #[tokio::test]
        async fn versions_go_on_after_a_restart_with_a_snapshot() {
            let tmp = tempfile::TempDir::new().unwrap();
            let store = ResourceStore::new();
            store.create(ns_resource("kept")).unwrap();
            store.create(ns_resource("deleted")).unwrap();
            // No object has the highest version: it is the one of a deletion.
            let last = store.delete("Namespace", "", "deleted").unwrap();
            persist_snapshot(tmp.path(), &store).await.unwrap();

            let restored = restore(tmp.path()).await.unwrap();
            assert_eq!(held(&restored), held(&store));
            let next = restored.create(ns_resource("next")).unwrap();
            assert!(version(&last) < version(&next));
        }

        #[tokio::test]
        async fn versions_go_on_after_a_restart_with_a_log() {
            let tmp = tempfile::TempDir::new().unwrap();
            let (before, last) = logged(tmp.path(), ResourceStore::new(), async |store| {
                store.create(ns_resource("kept")).unwrap();
                store.create(ns_resource("deleted")).unwrap();
                store.update(ns_resource("kept")).unwrap();
                let last = store.delete("Namespace", "", "deleted").unwrap();
                (held(store), version(&last))
            })
            .await;

            let restored = restore(tmp.path()).await.unwrap();
            assert_eq!(held(&restored), before);
            let next = restored.create(ns_resource("next")).unwrap();
            assert!(last < version(&next));
        }

        #[tokio::test]
        async fn versions_go_on_after_a_restart_with_a_snapshot_and_a_log() {
            let tmp = tempfile::TempDir::new().unwrap();
            let (before, last) = logged(tmp.path(), ResourceStore::new(), async |store| {
                store.create(ns_resource("kept")).unwrap();
                store.create(ns_resource("changed")).unwrap();
                store.create(ns_resource("deleted")).unwrap();
                persist_snapshot(tmp.path(), store).await.unwrap();
                store.update(ns_resource("changed")).unwrap();
                store.create(ns_resource("added")).unwrap();
                let last = store.delete("Namespace", "", "deleted").unwrap();
                (held(store), version(&last))
            })
            .await;

            let restored = restore(tmp.path()).await.unwrap();
            assert_eq!(held(&restored), before);
            let next = restored.create(ns_resource("next")).unwrap();
            assert!(last < version(&next));
        }

        /// The log is written behind the store: what was given right before a
        /// sudden end is in no file, but a client may have seen it. The writer
        /// can be behind by as many events as the watch bus holds, 4096.
        #[tokio::test]
        async fn a_version_that_did_not_reach_the_disk_is_not_given_again() {
            let tmp = tempfile::TempDir::new().unwrap();
            let store = ResourceStore::new();
            let mut watch = store.subscribe();
            store.create(ns_resource("written")).unwrap();
            let written = watch.try_recv().unwrap().expect("one event");
            std::fs::create_dir_all(tmp.path().join("apiserver")).unwrap();
            let log = tmp.path().join("apiserver/wal.log");
            std::fs::write(log, encode_record(&written).unwrap()).unwrap();
            let mut last = 0;
            for _ in 0..4096 {
                last = version(&store.update(ns_resource("written")).unwrap());
            }

            let restored = restore(tmp.path()).await.unwrap();
            let next = restored.create(ns_resource("next")).unwrap();
            assert!(last < version(&next), "{last} and {}", version(&next));
        }

        /// A program that ends right after its start, and does so again and
        /// again, leaves nothing of its changes on the disk.
        #[tokio::test]
        async fn a_run_that_left_no_record_does_not_leave_its_versions_to_the_next() {
            let tmp = tempfile::TempDir::new().unwrap();
            let mut last = 0;
            for run in 0..4 {
                let store = restore(tmp.path()).await.unwrap();
                assert_eq!(store.list_all().len(), 0, "nothing was written");
                let first = version(&store.create(ns_resource("first")).unwrap());
                assert!(last < first, "run {run}: {last} and {first}");
                last = version(&store.update(ns_resource("first")).unwrap());
            }
        }

        /// A second program on the same directory reads the files, and ends
        /// because the ports are taken. It must not leave a snapshot that
        /// claims to have changes it has not seen: the records of the first
        /// program would be passed over at the next start.
        #[tokio::test]
        async fn a_second_start_on_the_same_directory_hides_no_change_of_the_first() {
            let tmp = tempfile::TempDir::new().unwrap();
            let first = Arc::into_inner(restore(tmp.path()).await.unwrap()).unwrap();
            let before = logged(tmp.path(), first, async |store| {
                store.create(ns_resource("before")).unwrap();
                drop(restore(tmp.path()).await.unwrap());
                store.create(ns_resource("after")).unwrap();
                store.delete("Namespace", "", "before").unwrap();
                held(store)
            })
            .await;
            let restored = restore(tmp.path()).await.unwrap();
            assert_eq!(held(&restored), before);
            assert_eq!(names(&restored), ["Namespace/after"]);
        }

        /// There is no start with less than there was, and the file stays where
        /// it is.
        #[tokio::test]
        async fn a_snapshot_that_cannot_be_read_is_kept() {
            let tmp = tempfile::TempDir::new().unwrap();
            let file = tmp.path().join("apiserver/snapshot.json");
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            let cut_off = &OLD_SNAPSHOT[..OLD_SNAPSHOT.len() / 2];
            std::fs::write(&file, cut_off).unwrap();
            let Err(error) = restore(tmp.path()).await else {
                panic!("it starts")
            };
            let error = format!("{error:#}");
            assert!(error.contains(file.to_str().unwrap()), "{error}");
            assert_eq!(std::fs::read(&file).unwrap(), cut_off);
        }

        /// The power can go in the middle of a write.
        #[tokio::test]
        async fn a_part_of_a_record_hides_no_later_change() {
            let tmp = tempfile::TempDir::new().unwrap();
            for name in ["first", "second", "third"] {
                let store = Arc::into_inner(restore(tmp.path()).await.unwrap()).unwrap();
                logged(tmp.path(), store, async |store| {
                    store.create(ns_resource(name)).unwrap();
                })
                .await;
                let log = tmp.path().join("apiserver/wal.log");
                let mut log = std::fs::OpenOptions::new().append(true).open(log).unwrap();
                std::io::Write::write_all(&mut log, &[40, 0, 0, 0, 0, 9]).unwrap();
            }
            let restored = restore(tmp.path()).await.unwrap();
            let expected = ["Namespace/first", "Namespace/second", "Namespace/third"];
            assert_eq!(names(&restored), expected);
        }

        /// The snapshot of every minute and the one at the end can fall together.
        #[tokio::test(flavor = "multi_thread")]
        async fn two_snapshots_do_not_take_each_others_files() {
            let tmp = tempfile::TempDir::new().unwrap();
            let store = Arc::new(ResourceStore::new());
            let mut all = tokio::task::JoinSet::new();
            for _ in 0..64 {
                let (dir, store) = (tmp.path().to_owned(), store.clone());
                all.spawn(async move { persist_snapshot(&dir, &store).await });
            }
            while let Some(written) = all.join_next().await {
                written.unwrap().unwrap();
            }
        }

        // ── Files of the program from before the store gave versions ──────

        // Written by cave-runtime at 71d266fd: a cluster of one node, objects
        // over HTTPS on port 6443, a snapshot (Ctrl-C), more changes, SIGKILL.
        // The versions in them are the ones that the requests carried: 1 for
        // most, 0, 500 and 2^64 - 1.
        const OLD_SNAPSHOT: &[u8] =
            include_bytes!("../tests/fixtures/apiserver_before_versions/snapshot.json");
        const OLD_LOG: &[u8] =
            include_bytes!("../tests/fixtures/apiserver_before_versions/wal.bin");

        fn old_files(snapshot: bool, log: bool) -> tempfile::TempDir {
            let tmp = tempfile::TempDir::new().unwrap();
            let dir = tmp.path().join("apiserver");
            std::fs::create_dir_all(&dir).unwrap();
            if snapshot {
                std::fs::write(dir.join("snapshot.json"), OLD_SNAPSHOT).unwrap();
            }
            if log {
                std::fs::write(dir.join("wal.log"), OLD_LOG).unwrap();
            }
            tmp
        }

        fn names(store: &ResourceStore) -> Vec<String> {
            let mut names: Vec<String> = store
                .list_all()
                .iter()
                .map(|o| format!("{}/{}", o.kind(), o.name()))
                .collect();
            names.sort();
            names
        }

        /// The state at the end of the old program, which only the log has.
        fn assert_old_state(store: &ResourceStore) {
            assert_eq!(
                names(store),
                [
                    "ConfigMap/late",
                    "ConfigMap/out-of-range",
                    "ConfigMap/settings",
                    "ConfigMap/without-version",
                    "Deployment/api",
                    "Namespace/demo",
                    "Pod/web",
                ]
            );
            let Ok(Resource::Pod(web)) = store.get("Pod", "demo", "web") else {
                panic!("the pod is there")
            };
            assert_eq!(web.status.phase, "Running");
            assert_eq!(web.spec.node_name.as_deref(), Some("node-a"));
            let Ok(Resource::Deployment(api)) = store.get("Deployment", "demo", "api") else {
                panic!("the deployment is there")
            };
            assert_eq!(api.spec.replicas, 3);
            assert_eq!(api.metadata.resource_version, 500);
        }

        #[tokio::test]
        async fn an_old_snapshot_is_read_and_the_versions_go_on_above_it() {
            let restored = restore(old_files(true, false).path()).await.unwrap();
            assert_eq!(
                names(&restored),
                [
                    "ConfigMap/out-of-range",
                    "ConfigMap/removed-late",
                    "ConfigMap/settings",
                    "ConfigMap/without-version",
                    "Deployment/api",
                    "Namespace/demo",
                    "Pod/web",
                ]
            );
            let next = restored.create(ns_resource("next")).unwrap();
            assert!(version(&next) > 500);
        }

        #[tokio::test]
        async fn old_files_are_read_and_every_object_can_be_written_after_that() {
            for snapshot in [true, false] {
                let restored = restore(old_files(snapshot, true).path()).await.unwrap();
                assert_old_state(&restored);
                for read in restored.list_all() {
                    let (id, before) = (format!("{}/{}", read.kind(), read.name()), version(&read));
                    assert_ne!(before, 0, "{id} has a version");
                    let written = version(&restored.update(read).unwrap());
                    assert!(before < written && 500 < written, "{id}");
                }
            }
        }

        /// A record as the program from before the store gave versions wrote it
        /// (d2a5a71a), for an object with this phase.
        fn old_record(op: u8, name: &str, phase: &str) -> Vec<u8> {
            let object = phased(name, phase).into_bytes();
            let mut record = (5 + object.len() as u32).to_le_bytes().to_vec();
            record.push(op);
            record.extend((object.len() as u32).to_le_bytes());
            record.extend(object);
            record
        }

        /// The JSON of that program, as in `tests/fixtures`.
        fn phased(name: &str, phase: &str) -> String {
            [
                r#"{"kind":"Namespace","api_version":"v1","metadata":{"name":""#,
                name,
                r#"","namespace":"","uid":"00000000-0000-4000-8000-000000000421","#,
                r#""resource_version":1,"creation_timestamp":"2026-12-23T07:00:00Z","#,
                r#""labels":{},"annotations":{},"owner_references":[],"finalizers":[],"#,
                r#""deletion_timestamp":null},"status":{"phase":""#,
                phase,
                r#""}}"#,
            ]
            .concat()
        }

        /// A folder with a snapshot in the old form, an array, and a log.
        fn old_folder(saved: &[(&str, &str)], log: &[u8]) -> (tempfile::TempDir, Vec<u8>) {
            let tmp = tempfile::TempDir::new().unwrap();
            let dir = tmp.path().join("apiserver");
            std::fs::create_dir_all(&dir).unwrap();
            let saved: Vec<String> = saved.iter().map(|(n, p)| phased(n, p)).collect();
            let saved = format!("[{}]", saved.join(",")).into_bytes();
            std::fs::write(dir.join("snapshot.json"), &saved).unwrap();
            std::fs::write(dir.join("wal.log"), log).unwrap();
            (tmp, saved)
        }

        fn phases(store: &ResourceStore) -> Vec<(String, String)> {
            let held = held(store);
            let text = |value: &serde_json::Value| value.as_str().unwrap().to_owned();
            let held = held.as_array().unwrap().iter();
            held.map(|o| (text(&o["metadata"]["name"]), text(&o["status"]["phase"])))
                .collect()
        }

        fn these(phases: &[(&str, &str)]) -> Vec<(String, String)> {
            let owned = phases.iter().map(|(n, p)| (n.to_string(), p.to_string()));
            owned.collect()
        }

        /// The old program went on writing behind a part of a record.
        #[tokio::test]
        async fn a_part_of_a_record_in_an_old_log_hides_nothing_behind_it() {
            let before = [
                old_record(OP_ADDED, "k", "before it"),
                old_record(OP_ADDED, "gone", "x"),
            ];
            let cut = old_record(OP_ADDED, "part", "x");
            let later = [
                old_record(OP_MODIFIED, "k", "a day later"),
                old_record(OP_DELETED, "gone", "x"),
                old_record(OP_ADDED, "new", "x"),
            ];
            let expected = [("k", "a day later"), ("new", "x")];
            for place in 1..cut.len() {
                let log = [&before.concat(), &cut[..place], &later.concat()].concat();
                let (tmp, _) = old_folder(&expected, &log);
                for start in 0..2 {
                    let store = Arc::into_inner(restore(tmp.path()).await.unwrap()).unwrap();
                    assert_eq!(phases(&store), these(&expected), "cut at {place}, {start}");
                    logged(tmp.path(), store, async |_| {}).await;
                }
            }
        }

        /// The files whose names begin with `name`.
        fn kept(tmp: &tempfile::TempDir, name: &str) -> Vec<Vec<u8>> {
            let files = std::fs::read_dir(tmp.path().join("apiserver")).unwrap();
            let files = files.map(|file| file.unwrap());
            let files = files.filter(|f| f.file_name().to_string_lossy().starts_with(name));
            files.map(|f| std::fs::read(f.path()).unwrap()).collect()
        }

        /// More changes were waiting than the old program could hold: its log
        /// lacks some that its snapshot has.
        #[tokio::test]
        async fn what_an_old_log_lacks_comes_from_the_snapshot() {
            let log = [
                old_record(OP_ADDED, "changed", "old"),
                old_record(OP_ADDED, "logged", "1"),
                old_record(OP_MODIFIED, "logged", "2"),
                // Behind the snapshot.
                old_record(OP_MODIFIED, "logged", "3"),
                old_record(OP_MODIFIED, "later", "last"),
            ];
            let saved = [
                ("changed", "new"),
                ("later", "lost"),
                ("logged", "2"),
                ("never", "x"),
            ];
            let (tmp, saved) = old_folder(&saved, &log.concat());
            let expected = these(&[
                ("changed", "new"),
                ("later", "last"),
                ("logged", "3"),
                ("never", "x"),
            ]);
            for _ in 0..2 {
                let store = restore(tmp.path()).await.unwrap();
                assert_eq!(phases(&store), expected);
            }
            assert_eq!(kept(&tmp, "snapshot.json.kept"), [saved]);
        }

        /// What a start cuts off the log is in a file beside it.
        #[tokio::test]
        async fn what_a_start_cuts_off_is_kept() {
            let (tmp, _) = old_folder(&[], &old_record(OP_ADDED, "whole", "x"));
            let end = &old_record(OP_ADDED, "part", "x")[..40];
            let log = tmp.path().join("apiserver/wal.log");
            let whole = std::fs::read(&log).unwrap();
            std::fs::write(&log, [&whole, end].concat()).unwrap();
            let store = Arc::into_inner(restore(tmp.path()).await.unwrap()).unwrap();
            logged(tmp.path(), store, async |_| {}).await;
            assert_eq!(std::fs::read(&log).unwrap(), whole);
            assert_eq!(kept(&tmp, "wal.log.cut"), [end]);
        }

        /// The log is never cut: the old records stay in front of the new ones.
        #[tokio::test]
        async fn old_records_do_not_come_back_once_there_is_a_new_snapshot() {
            let dir = old_files(true, true);
            let first = Arc::into_inner(restore(dir.path()).await.unwrap()).unwrap();
            let (before, last) = logged(dir.path(), first, async |store| {
                for read in store.list("ConfigMap", "demo") {
                    store.delete("ConfigMap", "demo", read.name()).unwrap();
                }
                persist_snapshot(dir.path(), store).await.unwrap();
                let last = store.create(ns_resource("after")).unwrap();
                (held(store), version(&last))
            })
            .await;

            let second = restore(dir.path()).await.unwrap();
            assert_eq!(held(&second), before);
            let next = second.create(ns_resource("next")).unwrap();
            assert!(last < version(&next));
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cluster::init;
    use tempfile::TempDir;

    #[tokio::test]
    async fn load_returns_none_when_no_manifest() {
        let tmp = TempDir::new().unwrap();
        let dd = tmp.path().join("empty");
        let res = ClusterRuntime::load(Some(&dd)).await.unwrap();
        assert!(res.is_none());
    }

    #[tokio::test]
    async fn load_succeeds_after_init() {
        let tmp = TempDir::new().unwrap();
        let dd = tmp.path().join("cluster");
        init(&dd, "load-test", "127.0.0.1:6443", "single", "", 1, false).unwrap();
        let rt = ClusterRuntime::load(Some(&dd))
            .await
            .unwrap()
            .expect("manifest must load");
        assert_eq!(rt.manifest.cluster_name, "load-test");
        assert_eq!(rt.bootstrap_tokens.len(), 1);
    }

    #[tokio::test]
    async fn etcd_snapshot_roundtrips() {
        let tmp = TempDir::new().unwrap();
        let dd = tmp.path().join("cluster");
        init(&dd, "snap-test", "127.0.0.1:6443", "single", "", 1, false).unwrap();
        let rt = ClusterRuntime::load(Some(&dd)).await.unwrap().unwrap();

        // Put one key, persist, reload, verify.
        let put_req = cave_etcd::models::PutRequest {
            key: cave_etcd::b64::encode(b"hello"),
            value: cave_etcd::b64::encode(b"world"),
            lease: None,
            prev_kv: false,
        };
        rt.etcd_store.put(&put_req);
        rt.shutdown_persist().await.unwrap();
        assert!(dd.join("etcd/snapshot.bin").exists());

        let rt2 = ClusterRuntime::load(Some(&dd)).await.unwrap().unwrap();
        let range_req = cave_etcd::models::RangeRequest {
            key: cave_etcd::b64::encode(b"hello"),
            range_end: None,
            limit: None,
            revision: None,
            keys_only: false,
            count_only: false,
        };
        let resp = rt2.etcd_store.range(&range_req).expect("range");
        assert_eq!(resp.count, 1, "snapshot must round-trip the key");
    }

    fn test_listener_state(token: &str) -> ApiserverListenerState {
        ApiserverListenerState {
            resources: Arc::new(cave_apiserver::store::ResourceStore::new()),
            bootstrap_tokens: Arc::new(JoinTokens::new([token.to_string()])),
            ca_cert_pem: Arc::new(String::new()),
            ca_key_pem: Arc::new(String::new()),
            csrs: Arc::new(dashmap::DashMap::new()),
        }
    }

    #[tokio::test]
    async fn bootstrap_join_rejects_bad_token() {
        let listener_state = test_listener_state("good-token-1234567890");
        let resp = bootstrap_join(
            State(listener_state.clone()),
            Json(BootstrapJoinRequest {
                token: "bad".into(),
                node_name: "worker-1".into(),
            }),
        )
        .await;
        match resp {
            Err((status, _)) => assert_eq!(status, StatusCode::UNAUTHORIZED),
            Ok(_) => panic!("must reject"),
        }
    }

    #[tokio::test]
    async fn bootstrap_join_accepts_good_token() {
        let resp = bootstrap_join(
            State(test_listener_state("good-token-1234567890")),
            Json(BootstrapJoinRequest {
                token: "good-token-1234567890".into(),
                node_name: "worker-1".into(),
            }),
        )
        .await
        .expect("must accept");
        assert_eq!(resp.status, "accepted");
        assert_eq!(resp.node_name, "worker-1");
    }

    /// The answer does not say whether the store took the node.
    #[tokio::test]
    async fn bootstrap_join_registers_the_node() {
        let state = test_listener_state("good-token-1234567890");
        for _ in 0..2 {
            let request = BootstrapJoinRequest {
                token: "good-token-1234567890".into(),
                node_name: "worker-1".into(),
            };
            let answer = bootstrap_join(State(state.clone()), Json(request)).await;
            assert_eq!(answer.expect("must accept").status, "accepted");
            assert!(state.resources.get("Node", "", "worker-1").is_ok());
        }
        assert_eq!(state.resources.count("Node"), 1);
    }

    #[tokio::test]
    async fn bootstrap_join_requires_node_name() {
        let resp = bootstrap_join(
            State(test_listener_state("good-token-1234567890")),
            Json(BootstrapJoinRequest {
                token: "good-token-1234567890".into(),
                node_name: "".into(),
            }),
        )
        .await;
        match resp {
            Err((status, _)) => assert_eq!(status, StatusCode::BAD_REQUEST),
            Ok(_) => panic!("must reject empty node name"),
        }
    }

    /// End-to-end: generate a worker keypair + CSR, sign it with a freshly
    /// minted cluster CA, verify the leaf carries the locked subject and
    /// chains back to the CA.
    #[test]
    fn sign_kubelet_csr_emits_valid_chained_leaf() {
        use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, KeyPair, KeyUsagePurpose};
        // Cluster CA
        let ca_kp = KeyPair::generate().unwrap();
        let mut ca_params = CertificateParams::default();
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        ca_params
            .distinguished_name
            .push(DnType::CommonName, "test cluster CA");
        ca_params.key_usages.push(KeyUsagePurpose::KeyCertSign);
        let ca_cert = ca_params.self_signed(&ca_kp).unwrap();
        let ca_pem = ca_cert.pem();
        let ca_key_pem = ca_kp.serialize_pem();

        // Worker generates its own CSR. Deliberately requests an
        // *attacker-chosen* CN to verify the signer overrides it.
        let worker_kp = KeyPair::generate().unwrap();
        let mut worker_params = CertificateParams::default();
        worker_params
            .distinguished_name
            .push(DnType::CommonName, "system:masters"); // attempt at privilege escalation
        let csr_pem = worker_params
            .serialize_request(&worker_kp)
            .unwrap()
            .pem()
            .unwrap();

        let signed_pem = sign_kubelet_csr(&ca_pem, &ca_key_pem, &csr_pem, "worker-csr-1").unwrap();
        assert!(signed_pem.contains("BEGIN CERTIFICATE"));
        // The CN must be the locked `system:node:<name>`, not the
        // attacker-chosen `system:masters`.
        // We don't want to pull in another x509 crate just to assert this,
        // so we parse the leaf with rcgen's own params + check the DN.
        // (rcgen's `from_ca_cert_pem` will load *any* cert, not just CAs.)
        let leaf_params = rcgen::CertificateParams::from_ca_cert_pem(&signed_pem).unwrap();
        let dn_iter: Vec<_> = leaf_params.distinguished_name.iter().collect();
        let cn = dn_iter
            .iter()
            .find_map(|(t, v)| {
                if matches!(t, DnType::CommonName) {
                    match v {
                        rcgen::DnValue::PrintableString(s) => Some(s.as_str().to_string()),
                        rcgen::DnValue::Utf8String(s) => Some(s.clone()),
                        _ => None,
                    }
                } else {
                    None
                }
            })
            .unwrap_or_default();
        assert_eq!(cn, "system:node:worker-csr-1");
    }

    #[tokio::test]
    async fn submit_csr_rejects_bad_token() {
        // Mint a CA so the endpoint doesn't short-circuit on missing CA.
        let (ca_pem, ca_key_pem) = mint_test_ca();
        let listener_state = ApiserverListenerState {
            resources: Arc::new(cave_apiserver::store::ResourceStore::new()),
            bootstrap_tokens: Arc::new(JoinTokens::new(["good-token-1234567890".into()])),
            ca_cert_pem: Arc::new(ca_pem),
            ca_key_pem: Arc::new(ca_key_pem),
            csrs: Arc::new(dashmap::DashMap::new()),
        };
        let resp = submit_csr(
            State(listener_state),
            Json(CsrRequest {
                token: "bad".into(),
                node_name: "worker".into(),
                csr_pem: "ignored".into(),
                usage: "kubelet-client".into(),
            }),
        )
        .await;
        match resp {
            Err((status, _)) => assert_eq!(status, StatusCode::UNAUTHORIZED),
            Ok(_) => panic!("must reject bad token"),
        }
    }

    #[tokio::test]
    async fn submit_csr_returns_503_when_ca_missing() {
        let listener_state = test_listener_state("good-token-1234567890");
        let resp = submit_csr(
            State(listener_state),
            Json(CsrRequest {
                token: "good-token-1234567890".into(),
                node_name: "worker".into(),
                csr_pem: "ignored".into(),
                usage: "kubelet-client".into(),
            }),
        )
        .await;
        match resp {
            Err((status, _)) => assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE),
            Ok(_) => panic!("must 503 when CA is empty"),
        }
    }

    #[tokio::test]
    async fn submit_csr_rejects_unsupported_usage() {
        let (ca_pem, ca_key_pem) = mint_test_ca();
        let listener_state = ApiserverListenerState {
            resources: Arc::new(cave_apiserver::store::ResourceStore::new()),
            bootstrap_tokens: Arc::new(JoinTokens::new(["good-token-1234567890".into()])),
            ca_cert_pem: Arc::new(ca_pem),
            ca_key_pem: Arc::new(ca_key_pem),
            csrs: Arc::new(dashmap::DashMap::new()),
        };
        let resp = submit_csr(
            State(listener_state),
            Json(CsrRequest {
                token: "good-token-1234567890".into(),
                node_name: "worker".into(),
                csr_pem: "ignored".into(),
                usage: "server-auth".into(),
            }),
        )
        .await;
        match resp {
            Err((status, _)) => assert_eq!(status, StatusCode::BAD_REQUEST),
            Ok(_) => panic!("must reject non-kubelet-client usage"),
        }
    }

    #[tokio::test]
    async fn submit_csr_end_to_end() {
        use rcgen::{CertificateParams, DnType, KeyPair};
        let (ca_pem, ca_key_pem) = mint_test_ca();
        let listener_state = ApiserverListenerState {
            resources: Arc::new(cave_apiserver::store::ResourceStore::new()),
            bootstrap_tokens: Arc::new(JoinTokens::new(["good-token-1234567890".into()])),
            ca_cert_pem: Arc::new(ca_pem.clone()),
            ca_key_pem: Arc::new(ca_key_pem),
            csrs: Arc::new(dashmap::DashMap::new()),
        };
        // Worker-side CSR
        let kp = KeyPair::generate().unwrap();
        let mut params = CertificateParams::default();
        params
            .distinguished_name
            .push(DnType::CommonName, "ignored");
        let csr_pem = params.serialize_request(&kp).unwrap().pem().unwrap();

        let resp = submit_csr(
            State(listener_state.clone()),
            Json(CsrRequest {
                token: "good-token-1234567890".into(),
                node_name: "worker-e2e".into(),
                csr_pem,
                usage: "kubelet-client".into(),
            }),
        )
        .await
        .expect("CSR must be approved");
        assert_eq!(resp.status, "Approved");
        assert!(resp.certificate.contains("BEGIN CERTIFICATE"));
        assert_eq!(resp.ca, ca_pem);
        assert!(listener_state.csrs.contains_key(&resp.name));
    }

    #[tokio::test]
    async fn bootstrap_ca_returns_pem_or_503() {
        // Empty CA → 503
        let listener_state = test_listener_state("tok-1234567890ab");
        let resp = bootstrap_ca(State(listener_state)).await;
        assert!(resp.is_err());

        // Populated CA → 200 with the PEM
        let (ca_pem, _) = mint_test_ca();
        let listener_state = ApiserverListenerState {
            resources: Arc::new(cave_apiserver::store::ResourceStore::new()),
            bootstrap_tokens: Arc::new(JoinTokens::new(["tok-1234567890ab".into()])),
            ca_cert_pem: Arc::new(ca_pem.clone()),
            ca_key_pem: Arc::new(String::new()),
            csrs: Arc::new(dashmap::DashMap::new()),
        };
        let (status, _hdrs, body) = bootstrap_ca(State(listener_state))
            .await
            .expect("CA must be served");
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, ca_pem);
    }

    /// Simulate the crash-recovery path: writer task drains a few events
    /// from the broadcast, then we restore a fresh runtime from the on-disk
    /// snapshot + WAL.
    #[tokio::test]
    async fn wal_survives_simulated_crash() {
        let tmp = TempDir::new().unwrap();
        let dd = tmp.path().join("cluster");
        crate::cluster::init(&dd, "wal-test", "127.0.0.1:6443", "single", "", 1, false).unwrap();
        let rt = ClusterRuntime::load(Some(&dd)).await.unwrap().unwrap();

        // Start just the WAL writer, drive a few PUTs, and wait until they are
        // written.
        let wal_path = dd.join("etcd/wal.log");
        let log = EtcdLog::open(
            &dd,
            rt.etcd_store.clone(),
            rt.etcd_found.clone(),
            rt.numbers.logs.etcd.clone(),
        );
        let log = log.await.unwrap();

        for i in 0..5u32 {
            rt.etcd_store.put(&cave_etcd::models::PutRequest {
                key: format!("key-{i}"),
                value: format!("val-{i}"),
                lease: None,
                prev_kv: false,
            });
        }
        log.is_kept().await.unwrap();

        assert!(wal_path.exists(), "WAL file must exist after writes");
        let wal_size = std::fs::metadata(&wal_path).unwrap().len();
        assert!(wal_size > 0, "WAL must have content");

        // Don't snapshot — simulate SIGKILL between snapshots. Reload.
        drop(rt);
        let rt2 = ClusterRuntime::load(Some(&dd)).await.unwrap().unwrap();
        let range = cave_etcd::models::RangeRequest {
            key: String::new(),
            range_end: Some("\u{ffff}".into()),
            limit: None,
            revision: None,
            keys_only: false,
            count_only: false,
        };
        let resp = rt2.etcd_store.range(&range).expect("range");
        assert_eq!(resp.count, 5, "all 5 keys must replay from WAL");
    }

    fn mint_test_ca() -> (String, String) {
        use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, KeyPair, KeyUsagePurpose};
        let kp = KeyPair::generate().unwrap();
        let mut params = CertificateParams::default();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params
            .distinguished_name
            .push(DnType::CommonName, "test CA");
        params.key_usages.push(KeyUsagePurpose::KeyCertSign);
        let cert = params.self_signed(&kp).unwrap();
        (cert.pem(), kp.serialize_pem())
    }
}
