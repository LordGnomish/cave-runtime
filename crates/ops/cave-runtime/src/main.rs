// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! CAVE Unified Runtime — entry point.
//!
//! Single binary that hosts all enabled platform modules.
//! Native Okta/Keycloak auth, shared PostgreSQL, eBPF hooks.

use anyhow::Context;
use axum::{
    Router,
    extract::State,
    response::{Html, IntoResponse},
    routing::get,
};
use cave_auth::local_token::{self, LocalToken};
use cave_auth::people::{self, People, PeopleError};
use cave_auth::signing_key::{self, SigningKey};
use cave_core::config::ServerConfig;
use cave_core::temporary_folder::{self, TemporaryFolder};
use clap::{Parser, Subcommand};
use cluster_runtime::ClusterRuntime;
use futures::future::join_all;
use socket2::SockRef;
use std::convert::Infallible;
use std::future::{IntoFuture, pending};
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;
use tower_http::compression::CompressionLayer;
use tower_http::trace::TraceLayer;
use tracing::info;

mod cluster;
mod cluster_access;
mod cluster_defaults;
mod cluster_files;
mod cluster_runtime;
#[cfg(test)]
mod cluster_tests;
mod cluster_tls;
mod etcd_files;
mod front_door;
mod metrics;
#[cfg(target_os = "linux")]
mod node;
mod parts;
#[cfg(test)]
mod parts_tests;
mod portal;
mod raft_apply;
mod raft_command;
mod raft_core;
mod raft_driver;
mod raft_transport;
mod sign_in;
mod stop;
#[cfg(test)]
mod told_tests;

static PORTAL_HTML: &str = include_str!("portal_index.html");

/// How long a token for the administrator at this computer is good for. The
/// next one is written when half of it is over. A server that is killed leaves
/// one behind, so it is not longer than a server under load needs.
const LOCAL_TOKEN_LIFETIME: Duration = Duration::from_secs(2 * 60);
/// How often the server looks whether the next one is due: also how long it
/// takes after the computer has woken up. A look is one question to the disk.
const LOCAL_TOKEN_PERIOD: Duration = Duration::from_secs(1);

#[derive(Parser)]
#[command(
    name = "cave-runtime",
    version,
    about = "CAVE Platform Unified Runtime"
)]
struct Cli {
    /// Legacy: path to runtime config. Used when no subcommand is given
    /// (treated as implicit `serve --config <path>`).
    #[arg(short, long, default_value = "cave-runtime.yaml", global = true)]
    config: String,
    /// Legacy: override listen port for implicit `serve`.
    #[arg(short, long, global = true)]
    port: Option<u16>,
    /// Address to listen on. Only this computer reaches the default; `0.0.0.0`
    /// is every IPv4 address the computer has.
    #[arg(
        long,
        global = true,
        env = "CAVE_BIND",
        value_name = "ADDRESS",
        default_value_t = default_address()
    )]
    bind: IpAddr,
    /// Data dir. It holds the key the server signs its tokens with, which the
    /// first start makes. If `<data_dir>/cluster.json` exists, `serve` starts
    /// dedicated TLS listeners for cave-etcd (2379) and cave-apiserver (6443).
    /// Falls back to `$CAVE_DATA_DIR` or `$HOME/.cave/` when omitted.
    #[arg(long, global = true)]
    data_dir: Option<std::path::PathBuf>,
    #[command(flatten)]
    node: NodeOptions,
    #[command(subcommand)]
    command: Option<Command>,
}

/// This computer as a node of the cluster.
#[derive(clap::Args, Clone, Debug)]
struct NodeOptions {
    /// Run pods on this computer: it becomes a node of the cluster in the data
    /// folder, and the first start makes that cluster if there is none. Needs
    /// Linux, root, an OCI runtime (runc), nftables and iproute2.
    #[arg(long, global = true, env = "CAVE_RUN_PODS")]
    run_pods: bool,
    /// The name of this node; that of the computer if there is none.
    #[arg(long, global = true, env = "CAVE_NODE_NAME", value_name = "NAME")]
    node_name: Option<String>,
    /// The addresses for the pods of this node, a range no other network has.
    #[arg(
        long,
        global = true,
        env = "CAVE_POD_CIDR",
        value_name = "RANGE",
        default_value = "10.42.0.0/24"
    )]
    pod_cidr: ipnet::IpNet,
    /// The addresses of the pods of all nodes together.
    #[arg(
        long,
        global = true,
        env = "CAVE_CLUSTER_CIDR",
        value_name = "RANGE",
        default_value = "10.42.0.0/16"
    )]
    cluster_cidr: ipnet::IpNet,
}

fn default_address() -> IpAddr {
    let host = ServerConfig::default().host;
    host.parse().expect("the default host is an IP address")
}

#[derive(Subcommand)]
enum Command {
    /// Run the unified runtime (default if no subcommand is given).
    Serve,
    /// Manage cluster lifecycle: init, join, status, destroy.
    Cluster {
        #[command(subcommand)]
        cmd: cluster::ClusterCmd,
    },
    /// This computer as a node (`--run-pods`).
    Node {
        #[command(subcommand)]
        cmd: NodeCmd,
    },
}

#[derive(Subcommand)]
enum NodeCmd {
    /// Take away what stays when the server ends: the network of the pods and
    /// the rules for services. The server must not run.
    CleanUp {
        /// The pods too, with everything they have on this computer.
        #[arg(long)]
        with_pods: bool,
    },
}

/// What the log has when `RUST_LOG` does not say: the warnings of every part,
/// and what the server itself does.
const DEFAULT_LOG: &str = "warn,cave_runtime=info,tower_http=info";

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // First of all: this program is also the monitor of every container.
    cave_cri::monitor::run_if_requested();

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| DEFAULT_LOG.into()),
        )
        .json()
        .init();

    let cli = Cli::parse();

    // Dispatch non-serve subcommands and return early.
    match &cli.command {
        Some(Command::Cluster { cmd }) => {
            return cluster::dispatch(cmd.clone()).await;
        }
        Some(Command::Node {
            cmd: NodeCmd::CleanUp { with_pods },
        }) => {
            let folder = cave_core::data_dir::find(cli.data_dir.as_deref());
            let folder = folder.context("there is no data folder (--data-dir names one)")?;
            return clean_up(&folder, cli.node.pod_cidr, *with_pods).await;
        }
        Some(Command::Serve) | None => { /* fall through to serve */ }
    }

    info!(version = env!("CARGO_PKG_VERSION"), config = %cli.config, "Starting CAVE Unified Runtime");

    let data_dir = cave_core::data_dir::find(cli.data_dir.as_deref());
    let (mut signing_key, origin) = signing_key::load(data_dir.as_deref())?;
    let dev_mode = portal::auth::dev_mode()?;
    if dev_mode {
        // Everybody who asks gets a token then. It ends with this mode.
        signing_key = signing_key.for_dev_mode();
    }
    info!(from = %origin, dev_mode, "signing key");
    signing_key::install(signing_key.clone());

    // Developer mode has two users of its own.
    let people = match data_dir.as_deref().filter(|_| !dev_mode) {
        Some(folder) => people_in(folder).await?,
        None => None,
    };
    let settings = front_door::Settings::from_environment(signing_key.clone(), people)?;
    // Before the modules, because they need room there too.
    let files = temporary_files(&std::env::temp_dir())?;
    let data_folder = cli.data_dir.as_deref();
    let node = node_to_be(&cli.node, data_dir.as_deref())?;
    let cluster = ClusterRuntime::load(data_folder)
        .await
        .context("the cluster does not start")?;
    let mut local = Local::default();
    if let Some(cluster) = &cluster {
        // What is written on one port is there on the other.
        local.objects = cluster.apiserver_store.clone();
    }
    let metrics = metrics::Parts::new();
    let app = modules(data_folder, files.path(), settings, &metrics, &local).await?;
    let started = Started {
        node,
        cluster,
        local,
    };
    serve(cli, app, started, signing_key, data_dir, dev_mode, files).await
}

/// What there is before the ports open.
struct Started {
    /// The name of this node, if it is to be one.
    node: Option<String>,
    cluster: Option<ClusterRuntime>,
    local: Local,
}

/// What the parts of a node have in common with the routes.
struct Local {
    /// The objects of Kubernetes, those of the cluster if there is one.
    objects: Arc<cave_apiserver::store::ResourceStore>,
    net: Arc<cave_net::dataplane::NetState>,
    kubelet: Arc<cave_kubelet::agent::KubeletState>,
    cri: Arc<cave_cri::routes::CriState>,
    board: parts::Board,
}

impl Default for Local {
    fn default() -> Self {
        Self {
            objects: cave_apiserver::new_state(),
            net: cave_net::new_state(),
            kubelet: cave_kubelet::new_state(),
            cri: cave_cri::new_state(),
            board: Default::default(),
        }
    }
}

/// The name this computer gets as a node, if it is to be one and can. If
/// something is missing the server runs all the same, without pods.
#[cfg(target_os = "linux")]
fn node_to_be(
    options: &NodeOptions,
    data_dir: Option<&std::path::Path>,
) -> anyhow::Result<Option<String>> {
    if !options.run_pods {
        return Ok(None);
    }
    let missing = node::missing();
    if !missing.is_empty() {
        let missing = missing.join("; ");
        tracing::warn!("no pods run on this computer, although --run-pods says so: {missing}");
        return Ok(None);
    }
    let folder = data_dir.context("--run-pods needs a data folder (--data-dir names one)")?;
    let name = node::name(options.node_name.as_deref())?;
    if !folder.join("cluster.json").exists() {
        cluster::make(folder)?;
    }
    Ok(Some(name))
}

#[cfg(not(target_os = "linux"))]
fn node_to_be(
    options: &NodeOptions,
    _: Option<&std::path::Path>,
) -> anyhow::Result<Option<String>> {
    if options.run_pods {
        tracing::warn!(
            "no pods run on this computer, although --run-pods says so: they need Linux"
        );
    }
    Ok(None)
}

#[cfg(target_os = "linux")]
async fn clean_up(
    folder: &std::path::Path,
    range: ipnet::IpNet,
    with_pods: bool,
) -> anyhow::Result<()> {
    node::clean_up::run(folder, range, with_pods).await
}

#[cfg(not(target_os = "linux"))]
async fn clean_up(_: &std::path::Path, _: ipnet::IpNet, _: bool) -> anyhow::Result<()> {
    anyhow::bail!("only Linux can be a node")
}

/// A folder in `parent` for the files that this server has while it runs. What
/// servers that were killed have left there is removed first.
fn temporary_files(parent: &std::path::Path) -> anyhow::Result<TemporaryFolder> {
    const NAME: &str = "cave-runtime";
    let place = parent.display();
    if let Err(e) = temporary_folder::remove_abandoned(parent, NAME) {
        tracing::warn!(folder = %place, error = %e, "files of an earlier server stay behind");
    }
    TemporaryFolder::new(parent, NAME)
        .with_context(|| format!("no folder for temporary files in {place} (TMPDIR names another)"))
}

/// The people who can sign in. The server does the rest of its work without them
/// if the folder takes no file for them, or if there is one that it cannot
/// trust or read: a volume can set the permissions of the files anew at every
/// start. It makes nobody in their place.
async fn people_in(folder: &std::path::Path) -> anyhow::Result<Option<People>> {
    match People::open(folder).await {
        Ok((people, made)) => {
            if let Some(file) = made {
                let file = file.display();
                info!(%file, name = people::FIRST, "the first administrator, with the password in this file");
            }
            Ok(Some(people))
        }
        Err(error @ PeopleError::Kept(_)) => {
            tracing::error!(%error, "nobody can sign in with a password until the next start");
            Ok(None)
        }
        Err(error) => Err(error.into()),
    }
}

/// Every module the server has, behind the front door.
async fn modules(
    data_dir: Option<&std::path::Path>,
    temporary_files: &std::path::Path,
    front_door: front_door::Settings,
    metrics: &metrics::Parts,
    local: &Local,
) -> anyhow::Result<Router> {
    // Phase 1 states
    let net_state = local.net.clone();
    let kubelet_state = local.kubelet.clone();
    let scheduler_state = cave_scheduler::new_state();
    let apiserver_state = local.objects.clone();
    let etcd_state = cave_etcd::new_state();
    let cri_state = local.cri.clone();
    let secrets_state = Arc::new(cave_secrets::SecretsState::default());
    let lint_state = Arc::new(cave_lint::LintState::default());
    let flags_state = Arc::new(cave_flags::FlagsState::default());

    // Phase 2 states
    let vulns_state = Arc::new(cave_vulns::State::default());
    let sbom_state = Arc::new(cave_sbom::State::default());
    let uptime_state = Arc::new(cave_uptime::AppState::default());
    let cost_state = Arc::new(cave_cost::CostState::default());
    let sign_state = Arc::new(cave_sign::State::default());
    let forensics_state = Arc::new(cave_forensics::State::default());

    // Phase 3 states
    let devlake_state = Arc::new(cave_devlake::State::default());
    let ai_obs_state = Arc::new(cave_ai_obs::State::default());
    let pii_state = Arc::new(cave_pii::State::default());
    let incidents_state = Arc::new(cave_incidents::State::default());
    let chat_state = Arc::new(cave_chat::AppState::default());
    let slo_state = Arc::new(cave_slo::State::default());
    let alerts_state = Arc::new(cave_alerts::State::default());
    let profiler_state = Arc::new(cave_profiler::State::default());

    // Phase 4 states
    // (cave_registry::RegistryState lives inside cave_artifacts::harbor as of the
    //  multi-upstream consolidation; mounted via cave_artifacts::router below.)
    let workflows_state = Arc::new(cave_workflows::State::default());
    let scan_state = Arc::new(cave_scan::State::default());
    let portal_state = Arc::new(cave_portal::PortalState::default());
    // AdminState backs the per-module `/admin/*` views. Probe the data
    // dir for a kubeconfig; if found, install an `ApiserverClient` so
    // the admin views materialise live data from the apiserver instead
    // of seeded fixtures.
    let admin_state = Arc::new(cave_portal::admin::state::AdminState::seeded());
    {
        use cave_portal::admin::runtime_client::{WireOutcome, probe_data_dir_for_runtime};
        let outcome = probe_data_dir_for_runtime(&admin_state, data_dir);
        match outcome {
            WireOutcome::Wired => {
                info!(data_dir = ?data_dir, "portal admin → ApiserverClient (real-runtime mode)");
            }
            WireOutcome::NoDataDir => {
                info!("portal admin → seeded fixtures (no data dir / no kubeconfig)");
            }
            WireOutcome::KubeconfigBroken => {
                tracing::warn!(
                    "portal admin → seeded fixtures (kubeconfig present but unparseable)"
                );
            }
        }
    }
    let scaffold_state = Arc::new(cave_scaffold::State::default());
    let chaos_state = Arc::new(cave_chaos::State::default());
    let policy_state = Arc::new(cave_policy::State::default());
    let dast_state = Arc::new(cave_dast::State::default());
    let backup_state = Arc::new(cave_backup::BackupState::default());
    let pam_state = Arc::new(cave_pam::State::default());

    // LLM Gateway
    let llm_gateway_state = Arc::new(cave_llm_gateway::GatewayState::default());

    // Infrastructure & Networking
    let api_gateway_state = Arc::new(cave_gateway::GatewayState::default());
    let dns_zones = Arc::new(cave_dns::zone::ZoneManager::default());
    let mesh_state = Arc::new(cave_mesh::MeshState::default());
    let cluster_state = Arc::new(cave_cluster::ClusterState::default());
    let infra_state = Arc::new(cave_infra::InfraState::default());

    // Data & Storage
    let pg_state = Arc::new(cave_rdbms_operator::PgState::default());
    let store_state = cave_store::StoreState::in_memory_with_files_in(temporary_files)
        .context("the store does not start")?;
    let streams_state = Arc::new(cave_streams::StreamsState::default());

    // Observability
    let metrics_state = cave_metrics::MetricsState::new();
    let logs_state = cave_logs::default_state();
    let trace_state = Arc::new(cave_trace::TraceState::new(
        &cave_trace::TraceConfig::default(),
    ));

    // Security & Admission
    let admission_state = Arc::new(cave_admission::AdmissionState::default());
    let security_state = Arc::new(cave_security::SecurityState::default());
    let vault_state = cave_vault::VaultState::new();

    // Developer Experience
    let dashboard_state = Arc::new(cave_dashboard::DashboardState::new());
    let docs_site_state = Arc::new(cave_docs_site::DocsSiteState::default());
    let deploy_state = Arc::new(cave_deploy::DeployState::default());
    let pipelines_state = Arc::new(cave_pipelines::State::default());
    let rollouts_state = Arc::new(cave_rollouts::RolloutsState::default());

    // Assets
    let artifacts_state = cave_artifacts::ArtifactsState::in_folder(temporary_files.to_owned());
    let artifacts_state = Arc::new(artifacts_state);
    artifacts_state.end_idle_uploads();

    // Governance
    let tracker_state = Arc::new(cave_tracker::TrackerState::default());
    let runbook_state = Arc::new(cave_runbook::RunbookState::default());
    let gitops_state = Arc::new(cave_gitops_config::routes::GitOpsAppState::default());
    let compliance_state = Arc::new(cave_compliance::ComplianceState::default());
    let cost_alloc_state = Arc::new(cave_cost_alloc::CostAllocState::default());

    // New crates (this session)
    let oncall_state = cave_oncall::new_state();
    let container_scan_state = cave_container_scan::new_state();
    let erp_state = cave_erp::new_state();
    let crm_state = cave_crm::new_state();
    let docdb_state = cave_docdb::new_state();
    let rdbms_state = cave_rdbms::new_state();
    let kamaji_state = Arc::new(cave_kamaji::KamajiState::default());

    // Start background tasks
    metrics_state.start_background_tasks();

    // Populate parity cache at startup by discovering every crate that ships a
    // `parity.manifest.toml`. The workspace root is taken from
    // `CAVE_WORKSPACE_ROOT` (defaults to the current working directory).
    {
        let workspace_root = std::env::var("CAVE_WORKSPACE_ROOT").unwrap_or_else(|_| ".".into());
        let mut cache = portal_state.parity_cache.write().await;
        for d in cave_kernel::parity::discover_workspace(&workspace_root) {
            cache.insert(d.report.module.clone(), d.report);
        }
        info!(
            modules = cache.len(),
            "parity cache populated from manifests"
        );
    }

    let app = Router::new()
        // Portal UI
        .route("/", get(portal))
        // Core health endpoints
        .route("/health", get(health).with_state(local.board.clone()))
        .route("/ready", get(ready).with_state(local.board.clone()))
        // cave-apiserver has the other two of the three, /healthz and /readyz.
        .route("/livez", get(livez))
        // API
        .route("/api/modules", get(api_modules))
        .route(
            "/api/health",
            get(api_health).with_state(local.board.clone()),
        )
        // Workspace parity-index passthrough — the on-disk artifact at
        // docs/parity/parity-index.json is regenerated by
        // scripts/build-parity-index.py and embedded by
        // cave-portal::admin::compliance. Surface it on a dedicated
        // /api/parity endpoint so portal-web (and external dashboards)
        // can fetch the live blob without going through the compliance
        // dashboard's HTML view.
        .route("/api/parity", get(api_parity))
        // cave-cache is a standalone RESP server — surface a small admin health here.
        .route("/api/cache/health", get(api_cache_health))
        // controller-manager + cloud-controller-manager admin (in-tree library crates,
        // surfaced as inline endpoints — no separate axum router needed).
        .route(
            "/api/portal/controller-manager/health",
            get(api_controller_manager_health).with_state(local.board.clone()),
        )
        .route(
            "/api/controller-manager/leader",
            get(api_controller_manager_leader).with_state(local.board.clone()),
        )
        .route(
            "/api/controller-manager/controllers",
            get(api_controller_manager_controllers),
        )
        .route(
            "/api/controller-manager/status",
            get(api_controller_manager_status).with_state(local.board.clone()),
        )
        .route(
            "/api/controller-manager/parity",
            get(api_controller_manager_parity),
        )
        .route(
            "/api/portal/cloud-controller-manager/health",
            get(api_cloud_controller_manager_health),
        )
        .route(
            "/api/cloud-controller-manager/cloud-controllers",
            get(api_cloud_controller_manager_controllers),
        )
        .route(
            "/api/cloud-controller-manager/status",
            get(api_cloud_controller_manager_status),
        )
        .route(
            "/api/cloud-controller-manager/parity",
            get(api_cloud_controller_manager_parity),
        )
        // Phase 1 module routers
        .merge(cave_net::router(net_state))
        .merge(cave_kubelet::router(kubelet_state))
        .merge(cave_scheduler::router(scheduler_state))
        .merge(cave_apiserver::router(apiserver_state))
        .merge(cave_etcd::router(etcd_state))
        .merge(cave_cri::router(cri_state))
        .merge(cave_secrets::router(secrets_state))
        .merge(cave_lint::router(lint_state))
        .merge(cave_flags::router(flags_state))
        .merge(cave_docs::router())
        .merge(cave_status::router())
        .merge(cave_changelog::router())
        .merge(cave_certs::router())
        // Phase 2
        .merge(cave_vulns::router(vulns_state))
        .merge(cave_sbom::router(sbom_state))
        .merge(cave_uptime::router(uptime_state))
        .merge(cave_cost::router(cost_state))
        .merge(cave_sign::router(sign_state))
        .merge(cave_forensics::router(forensics_state))
        // Phase 3
        .merge(cave_devlake::router(devlake_state))
        .merge(cave_ai_obs::router(ai_obs_state))
        .merge(cave_pii::router(pii_state))
        .merge(cave_incidents::router(incidents_state))
        .merge(cave_chat::router(chat_state))
        .merge(cave_slo::router(slo_state))
        .merge(cave_alerts::router(alerts_state))
        .merge(cave_profiler::router(profiler_state))
        // Phase 4
        // cave_registry routes are now served by cave_artifacts::router (harbor sub-module).
        .merge(cave_workflows::router(workflows_state))
        .merge(cave_scan::router(scan_state))
        .merge(cave_portal::router(portal_state))
        // Per-module /admin/* views (compliance dashboard, keda, vault,
        // grafana, ...). `admin_state` was built at line ~120 above
        // (with the optional RaftBridge-backed runtime client wired
        // via probe_data_dir_for_runtime). Mount the admin router
        // here so the HTTPS surface actually serves what the
        // dashboard tests verify.
        .merge(cave_portal::admin::router(admin_state.clone()))
        .merge(cave_scaffold::router(scaffold_state))
        .merge(cave_chaos::router(chaos_state))
        .merge(cave_policy::router(policy_state))
        .merge(cave_dast::router(dast_state))
        .merge(cave_backup::router(backup_state))
        .merge(cave_pam::router(pam_state))
        // LLM Gateway
        .merge(cave_llm_gateway::router(llm_gateway_state))
        // Infrastructure & Networking
        .merge(cave_gateway::router(api_gateway_state))
        .merge(cave_dns::router(dns_zones))
        .merge(cave_mesh::router(mesh_state))
        .merge(cave_cluster::router(cluster_state))
        .merge(cave_infra::router(infra_state))
        // Data & Storage
        .merge(cave_rdbms_operator::router(pg_state))
        .merge(cave_store::router(store_state))
        .merge(cave_streams::router(streams_state))
        // Observability
        .merge(cave_metrics::router(metrics_state.clone()))
        .merge(cave_logs::router(logs_state))
        .merge(cave_trace::router(trace_state))
        // Security & Admission
        .merge(cave_admission::router(admission_state))
        .merge(cave_security::router(security_state))
        .merge(cave_vault::router(vault_state))
        // Developer Experience
        .merge(cave_dashboard::router(dashboard_state))
        .merge(cave_docs_site::router(docs_site_state))
        .merge(cave_deploy::router(deploy_state))
        .merge(cave_pipelines::router(pipelines_state))
        .merge(cave_rollouts::router(rollouts_state))
        // Assets
        .merge(cave_artifacts::router(artifacts_state))
        // Governance
        .merge(cave_tracker::router(tracker_state))
        .merge(cave_runbook::router(runbook_state))
        .merge(cave_gitops_config::router(gitops_state))
        .merge(cave_compliance::router(compliance_state))
        .merge(cave_cost_alloc::router(cost_alloc_state))
        // New crates (this session)
        .merge(cave_oncall::router(oncall_state))
        .merge(cave_container_scan::router(container_scan_state))
        .merge(cave_erp::router(erp_state))
        .merge(cave_crm::router(crm_state))
        .merge(cave_docdb::router(docdb_state.clone()))
        .merge(cave_rdbms::router(rdbms_state.clone()))
        .merge(cave_kamaji::router(kamaji_state))
        // Auth endpoints
        .merge(cave_auth::auth_routes::router())
        // Keycloak Admin REST — identity-provider/instances + authentication/flows.
        // Both routers carry their own state internally.
        .merge(cave_auth::admin_idp::router(
            cave_auth::admin_idp::AdminIdpState::new(),
        ))
        .merge(cave_auth::admin_flows::router(
            cave_auth::admin_flows::AdminFlowsState::new(),
        ))
        // Portal-facing handlers: persona auth, upstream tracker, ADR browser, attribution
        .merge(portal::router())
        // The people of the server
        .merge(sign_in::router(front_door.sign_in())?)
        .merge(metrics.page.router())
        // Custom 404 for unmatched routes — styled HTML page for browser
        // navigation (e.g. a stale `/portal/<gone>` bookmark), JSON for
        // `/api/*` clients. Wrapped by `api_no_cache_layer` below so the
        // error page is never cached either.
        .fallback(not_found);
    // Who may use what is in `front_door/table.rs`.
    // A token for whoever asks. It is in no release.
    #[cfg(feature = "developer-mode")]
    let app = app.merge(cave_auth::auth_routes::for_developers());
    let app = front_door::before(app, front_door, &metrics.http)
        // Middleware
        .layer(axum::middleware::from_fn(api_no_cache_layer))
        // The path without the rest of the address, which can have a name or
        // a token in it.
        .layer(
            TraceLayer::new_for_http().make_span_with(|request: &axum::extract::Request| {
                let (method, path) = (request.method(), request.uri().path());
                tracing::debug_span!("request", %method, path, version = ?request.version())
            }),
        )
        .layer(CompressionLayer::new());
    Ok(app)
}

/// Listens, answers, and ends when somebody says so.
async fn serve(
    cli: Cli,
    app: Router,
    started: Started,
    signing_key: SigningKey,
    data_dir: Option<std::path::PathBuf>,
    dev_mode: bool,
    temporary_files: TemporaryFolder,
) -> anyhow::Result<()> {
    // If the data dir is one of a cluster, the ports of the cluster open:
    // 2379 for etcd and 6443 for the apiserver, with TLS. One that cannot open
    // them as they should be ends the program and says why: there is no way to
    // go on without the check who is there.
    let Started {
        node,
        cluster,
        local,
    } = started;
    let mut opened = None;
    match &cluster {
        Some(cluster) => {
            info!(
                cluster = %cluster.manifest.cluster_name,
                data_dir = %cluster.data_dir.display(),
                "production-mode cluster detected — starting dedicated TLS listeners"
            );
            let ports = cluster.clone().open_ports().await;
            let ports = ports.context("the cluster does not start")?;
            info!(apiserver = %ports.apiserver, etcd = %ports.etcd, "the ports of the cluster are open");
            opened = Some(ports);
        }
        None => info!("no cluster.json found — development mode (unified listener only)"),
    }

    // `cavectl` asks this port when it is not told another.
    let port = cli.port.unwrap_or_else(|| ServerConfig::default().port);
    let listener = tokio::net::TcpListener::bind((cli.bind, port))
        .await
        .with_context(|| {
            let address = cli.bind;
            format!("cannot listen on {address} port {port} (--bind and --port name others)")
        })?;
    let address = listener.local_addr()?;
    // Before there is anything that the server has to take along when it ends.
    let mut requests = stop::Requests::listen()?;
    // Only the server that has the port writes a file for it: another one,
    // which ends above, leaves it alone.
    let here = local_token::addresses_here(address, takes_ipv4_too(&listener));
    let mut tokens = match data_dir {
        Some(folder) => first_local_tokens(&signing_key, &folder, &here),
        None => vec![],
    };
    if tokens.is_empty() {
        let why = match here.is_empty() {
            true => "the server is not at a loopback address",
            false => "there is no data folder",
        };
        tracing::warn!("no token for the administrator at this computer: {why}");
    }
    if !address.ip().to_canonical().is_loopback() {
        tracing::warn!("{}", for_others(dev_mode));
    }
    // The last thing that starts, and the first that ends.
    #[cfg(target_os = "linux")]
    let parts = match (node, &cluster, &opened) {
        (Some(name), Some(cluster), Some(ports)) => {
            info!(node = %name, "this computer runs pods");
            let (range, all) = (cli.node.pod_cidr, cli.node.cluster_cidr);
            Some(node::begin(&name, range, all, cluster, ports, &local)?)
        }
        _ => None,
    };
    #[cfg(not(target_os = "linux"))]
    let _ = (node, opened, local);
    info!(%address, "CAVE Runtime listening");
    // `into_make_service_with_connect_info::<SocketAddr>()` is required by
    // every handler that extracts `ConnectInfo<SocketAddr>` (gateway proxy
    // fallback, DoH server, etc.). Without it, those handlers return
    // 500 "Missing request extension: ConnectInfo<SocketAddr>" — the
    // 2026-05-26 /api/parity bug that made the portal compliance page
    // un-loadable.
    let server = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    );
    // The files are looked after here and not where requests are answered: a
    // disk can be slow.
    let serving = tokio::spawn(server.into_future());
    let ended = tokio::select! {
        served = serving => Err(served),
        signal = requests.next() => Ok(signal),
        never = look_after(&mut tokens) => match never {},
    };
    #[cfg(target_os = "linux")]
    if let Some(parts) = parts {
        info!("the parts of the node end; its pods and services go on");
        parts.stop().await;
    }
    // The port is still taken. When it is free, whoever takes it could get a
    // token that is still there.
    for token in &mut tokens {
        if let Err(e) = token.remove() {
            let file = token.file().display();
            tracing::warn!(%file, error = %e, "the token stays behind");
        }
    }
    if let Some(cluster) = cluster {
        info!("persisting the snapshots of the cluster");
        if let Err(e) = cluster.shutdown_persist().await {
            tracing::warn!(error = %e, "the snapshots are not written");
        }
    }
    // Nothing is dropped when a signal ends the process.
    if let Err(e) = temporary_files.remove() {
        tracing::warn!(error = %e, "temporary files stay behind");
    }
    match ended {
        Ok(signal) => {
            info!(%signal, "CAVE Runtime ends");
            stop::end_by(signal)
        }
        Err(served) => Ok(served??),
    }
}

/// Whether a server on `[::]` also gets what is sent to an IPv4 address. That
/// is up to the system, and to how somebody has set it up.
fn takes_ipv4_too(listener: &tokio::net::TcpListener) -> bool {
    let only_ipv6 = SockRef::from(listener).only_v6();
    only_ipv6.is_ok_and(|only_ipv6| !only_ipv6)
}

/// Writes a token for the administrator at this computer for each address where
/// a program finds the server here. The server does without it if it has to.
fn first_local_tokens(
    key: &SigningKey,
    folder: &std::path::Path,
    here: &[std::net::SocketAddr],
) -> Vec<LocalToken> {
    let new = |at: &_| LocalToken::new(key.clone(), folder, *at, LOCAL_TOKEN_LIFETIME);
    let mut tokens: Vec<_> = here.iter().map(new).collect();
    for token in &mut tokens {
        let kept = token.keep(chrono::Utc::now().timestamp());
        let file = token.file().display();
        match kept {
            Ok(()) => info!(%file, "token for the administrator at this computer"),
            Err(e) => no_local_token(&file, &e),
        }
    }
    tokens
}

fn no_local_token(file: &impl std::fmt::Display, e: &std::io::Error) {
    tracing::warn!(%file, error = %e, "no token for the administrator at this computer");
}

/// Keeps a good token in each file, for as long as somebody waits for this.
async fn look_after(tokens: &mut [LocalToken]) -> Infallible {
    join_all(tokens.iter_mut().map(|token| {
        let file = token.file().display().to_string();
        token.look_after(LOCAL_TOKEN_PERIOD, move |e| no_local_token(&file, &e))
    }))
    .await;
    // Without a token there is nothing to do.
    pending().await
}

/// What it means to listen on an address that is not for this computer alone.
fn for_others(dev_mode: bool) -> &'static str {
    if dev_mode {
        "other computers can reach this server, and with CAVE_DEV_MODE everyone who does can \
         have an administrator's token from it; with --bind 127.0.0.1 only this computer can"
    } else {
        "other computers can reach this server: what they send and get is not encrypted, tokens \
         included, and some paths answer without a token; with --bind 127.0.0.1 only this \
         computer can"
    }
}

/// The front page, or the way to the sign-in: ADR-PORTAL-AUTH-001, section 2.
async fn portal(
    claims: Option<axum::Extension<cave_auth::jwt_middleware::JwtClaims>>,
) -> axum::response::Response {
    match claims {
        Some(_) => Html(PORTAL_HTML).into_response(),
        None => sign_in::portal::found(sign_in::portal::LOGIN),
    }
}

/// Styled fallback page for unmatched non-API routes (custom 404).
static PORTAL_404_HTML: &str = include_str!("portal_error.html");

/// Custom 404 fallback: a styled HTML page for browser navigation, JSON for
/// `/api/*` clients. Reached for any route not matched by the merged routers.
async fn not_found(uri: axum::http::Uri) -> axum::response::Response {
    use axum::http::StatusCode;
    use axum::response::IntoResponse;
    if uri.path().starts_with("/api/") {
        return (
            StatusCode::NOT_FOUND,
            axum::Json(serde_json::json!({ "error": "not_found", "path": uri.path() })),
        )
            .into_response();
    }
    (StatusCode::NOT_FOUND, Html(PORTAL_404_HTML)).into_response()
}

/// The names of the parts of the node and how they are. Why one is not ready is
/// in the log, and not here, where everybody asks.
async fn health(State(board): State<parts::Board>) -> axum::Json<serde_json::Value> {
    let all = board.all().into_iter();
    let parts = all.map(|part| (part.name.to_string(), part.state.word().into()));
    axum::Json(serde_json::json!({
        "status": if board.is_ready() { "ok" } else { "degraded" },
        "parts": serde_json::Map::from_iter(parts),
        "runtime": "cave-runtime",
        "version": env!("CARGO_PKG_VERSION"),
        "upstream_tracked": cave_upstream::TRACKED_PROJECTS.len(),
    }))
}

/// Ready when every part of the node is; without a node, from the start.
async fn ready(State(board): State<parts::Board>) -> impl IntoResponse {
    let is_ready = board.is_ready();
    let status = match is_ready {
        true => axum::http::StatusCode::OK,
        false => axum::http::StatusCode::SERVICE_UNAVAILABLE,
    };
    (status, axum::Json(serde_json::json!({ "ready": is_ready })))
}

async fn livez() -> &'static str {
    "ok"
}

async fn api_modules() -> axum::Json<serde_json::Value> {
    let phase1 = [
        "secrets",
        "lint",
        "docs",
        "status",
        "changelog",
        "certs",
        "portal",
    ];
    let modules = cave_upstream::TRACKED_PROJECTS
        .iter()
        .map(|p| {
            let live = phase1.contains(&p.cave_module.trim_start_matches("cave-"));
            serde_json::json!({
                "id": p.cave_module.trim_start_matches("cave-"),
                "crate": p.cave_module,
                "upstream": p.name,
                "github": p.github_repo,
                "status": if live { "healthy" } else { "pending" },
                "track_features": p.track_features,
                "check_frequency": p.check_frequency,
            })
        })
        .collect::<Vec<_>>();

    axum::Json(serde_json::json!({
        "total": modules.len(),
        "modules": modules,
    }))
}

/// The work of these two is done by the apiserver of a cluster, so the part
/// `controllers` does not start them.
const DONE_BY_THE_APISERVER: [&str; 2] = ["generic-garbage-collector", "namespace-controller"];

/// What is told about the controllers: how the part of this program is that
/// runs them.
fn controllers(board: &parts::Board) -> (&'static str, usize, String) {
    let all = board.all();
    match all.into_iter().find(|part| part.name == "controllers") {
        Some(part) if part.state == parts::State::Ready => (
            "healthy",
            cave_controller_manager::run::CONTROLLERS.len() - DONE_BY_THE_APISERVER.len(),
            String::new(),
        ),
        Some(part) => (part.state.word(), 0, part.state.why().into()),
        None => ("not running", 0, "this program runs no controllers".into()),
    }
}

async fn api_controller_manager_health(
    State(board): State<parts::Board>,
) -> axum::Json<serde_json::Value> {
    let (status, active, why) = controllers(&board);
    axum::Json(serde_json::json!({
        "status": status,
        "why": why,
        "module": "cave-controller-manager",
        "upstream_version": cave_controller_manager::UPSTREAM_VERSION,
        "upstream_pkg": cave_controller_manager::UPSTREAM_PKG,
        "controllers_active": active,
    }))
}

/// Only one program runs the controllers, so it holds no lease.
async fn api_controller_manager_leader(
    State(board): State<parts::Board>,
) -> axum::Json<serde_json::Value> {
    let (_, active, _) = controllers(&board);
    let holder = std::env::var("CAVE_POD_NAME").unwrap_or_else(|_| "manager-0".into());
    let mut state = cave_controller_manager::leader_state(&holder);
    if active == 0 {
        state["holder_identity"] = serde_json::Value::Null;
    }
    state["controllers_active"] = active.into();
    axum::Json(state)
}

async fn api_controller_manager_controllers() -> axum::Json<serde_json::Value> {
    axum::Json(serde_json::json!({
        "total": cave_controller_manager::run::CONTROLLERS.len(),
        "controllers": cave_controller_manager::run::CONTROLLERS,
        "done_by_the_apiserver": DONE_BY_THE_APISERVER,
    }))
}

async fn api_controller_manager_status(
    State(board): State<parts::Board>,
) -> axum::Json<serde_json::Value> {
    let (status, active, why) = controllers(&board);
    axum::Json(serde_json::json!({
        "status": status,
        "why": why,
        "controllers_active": active,
        "upstream_version": cave_controller_manager::UPSTREAM_VERSION,
    }))
}

async fn api_controller_manager_parity() -> axum::Json<serde_json::Value> {
    match cave_controller_manager::calculate_parity() {
        Ok(r) => axum::Json(serde_json::to_value(r).unwrap_or(serde_json::Value::Null)),
        Err(e) => axum::Json(serde_json::json!({ "error": e })),
    }
}

async fn api_cloud_controller_manager_health() -> axum::Json<serde_json::Value> {
    axum::Json(serde_json::json!({
        // The crate has models of them, and nothing here runs one.
        "status": "not running",
        "module": "cave-cloud-controller-manager",
        "upstream_version": cave_cloud_controller_manager::UPSTREAM_VERSION,
        "controllers_active": 0,
        "providers": cave_cloud_controller_manager::PROVIDERS,
    }))
}

async fn api_cloud_controller_manager_controllers() -> axum::Json<serde_json::Value> {
    axum::Json(serde_json::json!({
        "total": cave_cloud_controller_manager::CLOUD_CONTROLLERS.len(),
        "controllers": cave_cloud_controller_manager::CLOUD_CONTROLLERS,
        "providers": cave_cloud_controller_manager::PROVIDERS,
    }))
}

async fn api_cloud_controller_manager_status() -> axum::Json<serde_json::Value> {
    axum::Json(cave_cloud_controller_manager::provider_snapshot())
}

async fn api_cloud_controller_manager_parity() -> axum::Json<serde_json::Value> {
    match cave_cloud_controller_manager::calculate_parity() {
        Ok(r) => axum::Json(serde_json::to_value(r).unwrap_or(serde_json::Value::Null)),
        Err(e) => axum::Json(serde_json::json!({ "error": e })),
    }
}

/// Middleware that forces `Cache-Control: no-store` on every response so
/// browsers (and intermediaries) re-fetch live HTML and JSON instead of
/// replaying a cached snapshot. The portal compliance/parity views
/// re-render on every navigation and stale rows from a 5-minute-old
/// cache confused operators during the 2026-05-26 deep-audit-refactor
/// ray. The 2026-05-27 portal-v3 fix scoped this to `/api/*` only, which
/// left the HTML portal_index + per-module SSR pages unprotected — back
/// button / bfcache then replayed pre-restart renders. portal-v4 extends
/// the policy to every path. Cost is zero: there are no static assets
/// (no ServeDir/bundle), the only sizeable response is the 82KB
/// self-contained `portal_index.html`, and Compression+TraceLayer still
/// run upstream.
async fn api_no_cache_layer(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::http::{HeaderValue, header};

    let mut response = next.run(req).await;
    let h = response.headers_mut();
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-store, no-cache, must-revalidate, max-age=0"),
    );
    h.insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    h.insert(header::EXPIRES, HeaderValue::from_static("0"));
    response
}

/// `GET /api/parity` — serve the live `docs/parity/parity-index.json`
/// blob. Falls back to the build-time embedded snapshot when the file
/// is absent (e.g. binary running outside the source tree). 2026-05-27
/// portal-v3 ray.
async fn api_parity() -> axum::response::Response {
    use axum::http::{StatusCode, header};
    use axum::response::IntoResponse;

    const EMBEDDED: &str = include_str!("../../../../docs/parity/parity-index.json");
    let workspace_root = std::env::var("CAVE_WORKSPACE_ROOT").unwrap_or_else(|_| ".".into());
    let on_disk = std::path::Path::new(&workspace_root).join("docs/parity/parity-index.json");
    let body = std::fs::read_to_string(&on_disk).unwrap_or_else(|_| EMBEDDED.to_string());
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        body,
    )
        .into_response()
}

async fn api_cache_health() -> axum::Json<serde_json::Value> {
    // cave-cache runs out-of-process as a RESP3 server.
    // This admin endpoint reports its in-tree presence and default port.
    let cfg = cave_cache::Config::default();
    axum::Json(serde_json::json!({
        "status": "healthy",
        "module": "cave-cache",
        "protocol": "RESP3 / RESP2",
        "bind": cfg.bind,
        "default_port": cfg.port,
        "default_databases": cfg.databases,
    }))
}

async fn api_health(State(board): State<parts::Board>) -> axum::Json<serde_json::Value> {
    let (controllers, ..) = controllers(&board);
    axum::Json(serde_json::json!({
        "runtime": {
            "status": "healthy",
            "version": env!("CARGO_PKG_VERSION"),
        },
        "modules": {
            "secrets": { "status": "healthy", "endpoint": "/api/secrets/health" },
            "lint":    { "status": "healthy", "endpoint": "/api/lint/health" },
            "docs":    { "status": "healthy", "endpoint": "/api/docs/health" },
            "status":  { "status": "healthy", "endpoint": "/api/status/health" },
            "changelog":{ "status": "healthy", "endpoint": "/api/changelog/health" },
            "certs":   { "status": "healthy", "endpoint": "/api/certs/health" },
            "portal":  { "status": "healthy", "endpoint": "/api/portal/health" },
            "controller-manager":      { "status": controllers, "endpoint": "/api/portal/controller-manager/health" },
            "cloud-controller-manager":{ "status": "not running", "endpoint": "/api/portal/cloud-controller-manager/health" },
            "pg":      { "status": "healthy", "endpoint": "/api/pg/health" },
            "docdb":   { "status": "healthy", "endpoint": "/api/docdb/health" },
            "cache":   { "status": "healthy", "endpoint": "/api/cache/health" },
        },
        "upstream_tracked": cave_upstream::TRACKED_PROJECTS.len(),
    }))
}
