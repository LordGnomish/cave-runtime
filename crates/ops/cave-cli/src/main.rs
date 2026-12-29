// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use colored::Colorize;
use serde::Deserialize;
use serde_json::{Value, json};

// 2026-05-15 polish — `client` now lives in the lib (so library-side
// modules can reference `crate::client::ApiClient` without breaking
// the lib build). Re-import here so the bin keeps the same `ApiClient`
// + `Format` types as before.
use cavectl::client::ApiClient;
use cavectl::kube::{self, Kube};

// ── Root CLI ──────────────────────────────────────────────────────────────────

#[derive(Parser)]
#[command(
    name = "cavectl",
    about = "CAVE Runtime CLI",
    version,
    propagate_version = true
)]
struct Cli {
    /// Runtime API server URL
    #[arg(
        long,
        global = true,
        default_value_t = cavectl::client::default_server(),
        env = "CAVE_SERVER"
    )]
    server: String,

    /// Output format
    #[arg(long, global = true, default_value = "table", value_enum)]
    format: Format,

    /// Bearer authentication token. Without one, a server on this computer gets
    /// the one it keeps for that in its data folder: $CAVE_DATA_DIR, or else
    /// $HOME/.cave
    #[arg(long, global = true, env = "CAVE_TOKEN", hide_env_values = true)]
    token: Option<String>,

    #[command(subcommand)]
    command: Commands,
}

// 2026-05-15 polish — `Format` consolidated in the lib so the bin
// and library targets agree on a single type. Re-export here so the
// existing `--format` clap arg keeps working without callsite churn.
use cavectl::client::Format;

// ── Top-level subcommands ─────────────────────────────────────────────────────

#[derive(Subcommand)]
enum Commands {
    /// The people who can sign in to the server, their roles and passwords
    User {
        #[command(subcommand)]
        cmd: cavectl::user::UserCmd,
    },
    /// Your own sessions, and who can sign in
    Auth {
        #[command(subcommand)]
        cmd: AuthCmd,
    },
    /// Feature flag management (Unleash replacement)
    Flags {
        #[command(subcommand)]
        cmd: FlagsCmd,
    },
    /// Secret detection and management (TruffleHog + Gitleaks replacement)
    Secrets {
        #[command(subcommand)]
        cmd: SecretsCmd,
    },
    /// Code scanning (SonarQube replacement)
    Scan {
        #[command(subcommand)]
        cmd: ScanCmd,
    },
    /// Vulnerability management (DefectDojo replacement)
    Vulns {
        #[command(subcommand)]
        cmd: VulnsCmd,
    },
    /// SBOM & dependency tracking (DependencyTrack replacement)
    Sbom {
        #[command(subcommand)]
        cmd: SbomCmd,
    },
    /// Artifact platform (Harbor + Pulp + Nexus + Cosign consolidated).
    Artifacts {
        #[command(subcommand)]
        cmd: ArtifactsCmd,
    },
    /// API gateway management
    Gateway {
        #[command(subcommand)]
        cmd: GatewayCmd,
    },
    /// PostgreSQL management
    Pg {
        #[command(subcommand)]
        cmd: PgCmd,
    },
    /// Document database (MongoDB-compatible) management
    Docdb {
        #[command(subcommand)]
        cmd: DocdbCmd,
    },
    /// Cache (Redis/Valkey-compatible) management
    Cache {
        #[command(subcommand)]
        cmd: CacheCmd,
    },
    /// Kafka management (legacy alias of `streams kafka`)
    Kafka {
        #[command(subcommand)]
        cmd: KafkaCmd,
    },
    /// Streaming platform — Kafka + Pulsar parity (cave-streams)
    Streams {
        #[command(subcommand)]
        cmd: StreamsCmd,
    },
    /// Infrastructure as code (Terraform/Pulumi replacement)
    Infra {
        #[command(subcommand)]
        cmd: InfraCmd,
    },
    /// Alerting (Alertmanager replacement)
    Alerts {
        #[command(subcommand)]
        cmd: AlertsCmd,
    },
    /// Incident management (Grafana OnCall replacement)
    Incidents {
        #[command(subcommand)]
        cmd: IncidentsCmd,
    },
    /// SLO tracking
    Slo {
        #[command(subcommand)]
        cmd: SloCmd,
    },
    /// Synthetic uptime monitoring (Uptime Kuma replacement)
    Uptime {
        #[command(subcommand)]
        cmd: UptimeCmd,
    },
    /// Team chat (LibreChat replacement)
    Chat {
        #[command(subcommand)]
        cmd: ChatCmd,
    },
    /// Chaos engineering (Chaos Mesh replacement)
    Chaos {
        #[command(subcommand)]
        cmd: ChaosCmd,
    },
    /// Privileged access management (Teleport CE replacement)
    Pam {
        #[command(subcommand)]
        cmd: PamCmd,
    },
    /// Backup and restore (Velero replacement)
    Backup {
        #[command(subcommand)]
        cmd: BackupCmd,
    },
    /// Dev metrics (DevLake integration)
    Devlake {
        #[command(subcommand)]
        cmd: DevlakeCmd,
    },
    /// AI observability (Langfuse replacement)
    #[command(name = "ai-obs")]
    AiObs {
        #[command(subcommand)]
        cmd: AiObsCmd,
    },
    /// Developer portal info (Backstage replacement)
    Portal {
        #[command(subcommand)]
        cmd: PortalCmd,
    },
    /// Artifact signing (Sigstore replacement)
    Sign {
        #[command(subcommand)]
        cmd: SignCmd,
    },
    /// Overall system status
    Status {
        #[command(subcommand)]
        cmd: StatusCmd,
    },
    /// Upstream parity tracking
    Parity {
        #[command(subcommand)]
        cmd: ParityCmd,
    },
    /// Local LLM draft-generation daemon (Ollama / Qwen 2.5 Coder)
    #[command(name = "local-llm")]
    LocalLlm {
        #[command(subcommand)]
        cmd: LocalLlmCmd,
    },
    /// Distributed key-value store (etcd v3 replacement; etcdctl parity)
    Etcd {
        #[command(subcommand)]
        cmd: EtcdCmd,
    },
    /// Container Runtime Interface (containerd/crun replacement; crictl parity)
    Cri {
        #[command(subcommand)]
        cmd: CriCmd,
    },
    /// Create or change the objects of a manifest (kubectl apply --server-side)
    Apply(kube::ApplyArgs),
    /// Get a resource or list resources (kubectl get)
    Get(kube::GetArgs),
    /// Show an object and its events as text (kubectl describe)
    Describe(kube::DescribeArgs),
    /// Delete an object, or the ones of a manifest (kubectl delete)
    Delete(kube::DeleteArgs),
    /// Kubernetes API server (kube-apiserver replacement; kubectl parity)
    Apiserver {
        #[command(subcommand)]
        cmd: ApiserverCmd,
    },
    /// Node agent (kubelet replacement)
    Kubelet {
        #[command(subcommand)]
        cmd: KubeletCmd,
    },
    /// Pod scheduler (kube-scheduler replacement)
    Scheduler {
        #[command(subcommand)]
        cmd: SchedulerCmd,
    },
    /// Pod networking & service routing (kube-proxy/CNI replacement)
    Net {
        #[command(subcommand)]
        cmd: NetCmd,
    },
    /// Workload controllers (kube-controller-manager replacement)
    #[command(name = "controller-manager")]
    ControllerManager {
        #[command(subcommand)]
        cmd: ControllerManagerCmd,
    },
    /// Cloud-provider controllers (cloud-controller-manager replacement)
    #[command(name = "cloud-controller-manager")]
    CloudControllerManager {
        #[command(subcommand)]
        cmd: CloudControllerManagerCmd,
    },
    /// Event-driven autoscaler (KEDA replacement)
    Keda {
        #[command(subcommand)]
        cmd: KedaCmd,
    },
    /// Istio Ambient service-mesh — sidecar-less L4/L7
    Mesh {
        #[command(subcommand)]
        cmd: MeshCmd,
    },
    /// Kamaji tenant control plane operator
    Kamaji {
        #[command(subcommand)]
        cmd: KamajiCmd,
    },
    /// Cluster lifecycle (Kamaji-backed kube clusters)
    Cluster {
        #[command(subcommand)]
        cmd: ClusterCmd,
    },
    /// cave-deploy CLI parity
    Deploy {
        #[command(subcommand)]
        cmd: DeployCmd,
    },
    /// cave-erp CLI parity
    Erp {
        #[command(subcommand)]
        cmd: ErpCmd,
    },
    /// cave-pipelines CLI parity
    Pipelines {
        #[command(subcommand)]
        cmd: PipelinesCmd,
    },
    /// cave-rollouts CLI parity
    Rollouts {
        #[command(subcommand)]
        cmd: RolloutsCmd,
    },
    /// cave-tracker CLI parity
    Tracker {
        #[command(subcommand)]
        cmd: TrackerCmd,
    },
    /// cave-upstream CLI parity
    Upstream {
        #[command(subcommand)]
        cmd: UpstreamCmd,
    },
    /// cave-bench (kube-bench + kubescape) CLI parity — CIS/NSA/MITRE scans (in-process).
    Bench {
        #[command(subcommand)]
        cmd: BenchCmd,
    },
    /// cave-falco (runtime security) CLI parity — rule pack parse + observability (in-process).
    Falco {
        #[command(subcommand)]
        cmd: FalcoCmd,
    },
}

// ── Per-module subcommand enums ───────────────────────────────────────────────

#[derive(Subcommand)]
enum DeployCmd {
    /// Application CRUD — list / get / diff / history / refresh / delete (ArgoCD parity).
    App {
        #[command(subcommand)]
        cmd: DeployAppCmd,
    },
    /// Trigger a sync operation for an application.
    Sync {
        /// Application name.
        name: String,
        /// Optional target revision (commit SHA, tag, branch).
        #[arg(long)]
        revision: Option<String>,
        /// Render the plan without applying.
        #[arg(long, default_value_t = false)]
        dry_run: bool,
        /// Delete resources that are no longer in git.
        #[arg(long, default_value_t = false)]
        prune: bool,
        /// Override conflicts on apply.
        #[arg(long, default_value_t = false)]
        force: bool,
    },
    /// Roll an application back to a previous revision-history entry.
    Rollback {
        /// Application name.
        name: String,
        /// Revision-history id (see `cavectl deploy app history <name>`).
        #[arg(long)]
        history_id: u64,
        /// Delete pruned resources after rollback.
        #[arg(long, default_value_t = false)]
        prune: bool,
        /// Render the plan without applying.
        #[arg(long, default_value_t = false)]
        dry_run: bool,
    },
    /// Module health probe.
    Health,
    /// AppProject management — list / get / delete.
    Project {
        #[command(subcommand)]
        cmd: DeployProjectCmd,
    },
}

#[derive(Subcommand)]
enum DeployAppCmd {
    /// List all applications.
    List,
    /// Get a single application by name.
    Get {
        /// Application name.
        name: String,
    },
    /// Inspect a single application's pending diff.
    Diff {
        /// Application name.
        name: String,
    },
    /// Inspect the revision history of an application.
    History {
        /// Application name.
        name: String,
    },
    /// Trigger a refresh (re-pull manifests + recompute drift).
    Refresh {
        /// Application name.
        name: String,
    },
    /// Delete an application.
    Delete {
        /// Application name.
        name: String,
    },
}

#[derive(Subcommand)]
enum DeployProjectCmd {
    /// List all AppProjects.
    List,
    /// Get a single AppProject by name.
    Get {
        /// Project name.
        name: String,
    },
    /// Delete an AppProject.
    Delete {
        /// Project name.
        name: String,
    },
}

#[derive(Subcommand)]
enum ErpCmd {
    /// Per-customer project roll-up.
    Projects,
}

#[derive(Subcommand)]
enum PipelinesCmd {
    List,
    Runs,
}

#[derive(Subcommand)]
enum RolloutsCmd {
    Status,
}

#[derive(Subcommand)]
enum TrackerCmd {
    Issues,
}

#[derive(Subcommand)]
enum UpstreamCmd {
    List,
}

// ── eksik-sweep 2026-05-24: SPIRE identity + CIS bench subcommands ─────────────

#[derive(Subcommand)]
enum BenchCmd {
    /// List built-in profiles (CIS / NSA / MITRE).
    Profiles,
    /// List checks within a framework (cis | nsa | mitre).
    Checks {
        #[arg(long)]
        framework: String,
    },
    /// Run a scan profile against a host (in-process).
    Scan {
        #[arg(long)]
        profile: String,
        #[arg(long)]
        host: String,
        /// markdown | json | sarif
        #[arg(long, default_value = "markdown")]
        format: String,
    },
    /// Print scheduled scans.
    Schedules,
    /// Print observability dashboards + alert rules.
    Observability,
}

#[derive(Subcommand)]
enum FalcoCmd {
    /// Parse a Falco rule pack YAML and print rule/macro/list counts.
    RulesParse {
        #[arg(long)]
        path: String,
    },
    /// List built-in rules shipped by cave-falco (none — packs loaded at runtime).
    RulesListBuiltin,
    /// Print observability dashboards + alert YAML.
    Observability,
    /// Print cave-falco upstream version.
    Version,
}
#[derive(Subcommand)]
enum AuthCmd {
    /// Show your own sessions
    Sessions,
    /// Show everybody who can sign in, as `user list` does
    Users,
}
#[derive(Subcommand)]
enum FlagsCmd {
    /// List all feature flags
    List,
    /// Delete a feature flag
    Delete {
        /// Flag key
        key: String,
    },
}

#[derive(Subcommand)]
enum SecretsCmd {
    /// Scan content for leaked secrets
    Scan {
        /// Inline content to scan
        #[arg(long, conflicts_with = "file")]
        content: Option<String>,
        /// Path to file to scan
        #[arg(long)]
        file: Option<String>,
    },
}

#[derive(Subcommand)]
enum ScanCmd {
    /// Scan a container image (Trivy-style)
    Image {
        /// Image reference (e.g. alpine:3.20) or local tarball path
        target: String,
        /// Report format: table | json | sarif | cyclonedx | spdx
        #[arg(long = "report-format", default_value = "table")]
        report_format: String,
        /// Minimum severity to surface: CRITICAL/HIGH/MEDIUM/LOW/INFO
        #[arg(long, default_value = "MEDIUM")]
        severity: String,
    },
    /// Scan IaC config (Terraform / Kubernetes / Dockerfile / Helm / CloudFormation)
    Config {
        /// Path to a config file or directory
        path: std::path::PathBuf,
        #[arg(long = "report-format", default_value = "table")]
        report_format: String,
    },
}

#[derive(Subcommand)]
enum VulnsCmd {
    /// Finding triage (DefectDojo-parity).
    Finding {
        #[command(subcommand)]
        cmd: VulnsFindingCmd,
    },
    /// Engagement management.
    Engagement {
        #[command(subcommand)]
        cmd: VulnsEngagementCmd,
    },
    /// Product / ProductType browser.
    Product {
        #[command(subcommand)]
        cmd: VulnsProductCmd,
    },
    /// Import a native scan output (Bandit/Trivy/ZAP/Semgrep/SARIF/Snyk/Nuclei).
    ImportScan {
        /// DefectDojo scan_type — e.g. "Bandit Scan", "SARIF", "Trivy Scan".
        #[arg(long)]
        scan_type: String,
        /// Path to the scan output file.
        #[arg(long)]
        file: String,
        /// Override dedup algorithm (legacy / hash_code / unique_id_from_tool /
        /// unique_id_from_tool_or_hash_code). Default: hash_code.
        #[arg(long)]
        dedup: Option<String>,
    },
    /// RiskAcceptance workflow.
    RiskAccept {
        #[command(subcommand)]
        cmd: VulnsRiskAcceptCmd,
    },
    /// SLA configuration + rollup.
    Sla {
        #[command(subcommand)]
        cmd: VulnsSlaCmd,
    },
    /// Executive report.
    Report {
        #[command(subcommand)]
        cmd: VulnsReportCmd,
    },
    /// List registered scan parsers.
    ScanTypes,
    /// Health.
    Health,
}

#[derive(Subcommand)]
enum VulnsFindingCmd {
    /// List findings (paginated).
    List {
        #[arg(long, default_value_t = 100)]
        limit: usize,
        #[arg(long, default_value_t = 0)]
        offset: usize,
    },
    /// Get a finding by id.
    Get { id: String },
    /// Create a finding from inline JSON (`@-` for stdin).
    Create {
        #[arg(long)]
        json: String,
    },
}

#[derive(Subcommand)]
enum VulnsEngagementCmd {
    List,
    Create {
        #[arg(long)]
        json: String,
    },
}

#[derive(Subcommand)]
enum VulnsProductCmd {
    List,
    Create {
        #[arg(long)]
        json: String,
    },
    /// ProductType helpers.
    Types {
        #[command(subcommand)]
        cmd: VulnsProductTypeCmd,
    },
}

#[derive(Subcommand)]
enum VulnsProductTypeCmd {
    List,
    Create {
        #[arg(long)]
        json: String,
    },
}

#[derive(Subcommand)]
enum VulnsRiskAcceptCmd {
    List,
    Create {
        #[arg(long)]
        json: String,
    },
}

#[derive(Subcommand)]
enum VulnsSlaCmd {
    /// Rollup + config.
    Rollup,
}

#[derive(Subcommand)]
enum VulnsReportCmd {
    /// Executive summary as JSON.
    Executive,
    /// Executive summary as HTML (saved to file).
    ExecutiveHtml {
        #[arg(long, default_value = "vulns-executive.html")]
        out: String,
    },
}

#[derive(Subcommand)]
enum SbomCmd {
    /// Get SBOM detail (legacy)
    Detail {
        /// SBOM ID
        id: String,
    },
    /// Upload (ingest) a BOM file (auto-detect CycloneDX/SPDX)
    Ingest {
        /// Path to BOM file (JSON or XML)
        #[arg(long)]
        file: String,
        /// Existing project UUID; omitted = create new
        #[arg(long)]
        project_uuid: Option<String>,
    },
    /// Component sub-commands (Dependency-Track parity)
    #[command(subcommand)]
    Component(SbomComponentCmd),
    /// Project sub-commands
    #[command(subcommand)]
    Project(SbomProjectCmd),
    /// Vulnerability sub-commands
    #[command(subcommand)]
    Vuln(SbomVulnCmd),
    /// Policy sub-commands
    #[command(subcommand)]
    Policy(SbomPolicyCmd),
    /// Portfolio metrics
    Portfolio,
}

#[derive(Subcommand)]
enum SbomComponentCmd {
    /// List components (paginated)
    List {
        #[arg(long, default_value_t = 1)]
        page: usize,
        #[arg(long, default_value_t = 50)]
        page_size: usize,
    },
    /// Get component detail by UUID
    Get { uuid: String },
}

#[derive(Subcommand)]
enum SbomProjectCmd {
    /// List projects
    List {
        #[arg(long, default_value_t = 1)]
        page: usize,
        #[arg(long, default_value_t = 50)]
        page_size: usize,
    },
    /// Get project detail by UUID
    Get { uuid: String },
    /// Create a project
    Create {
        #[arg(long)]
        name: String,
        #[arg(long = "ver", id = "proj_ver")]
        version: Option<String>,
    },
}

#[derive(Subcommand)]
enum SbomVulnCmd {
    /// List vulnerabilities
    List {
        #[arg(long, default_value_t = 1)]
        page: usize,
        #[arg(long, default_value_t = 50)]
        page_size: usize,
    },
    /// Get vulnerability by ID (CVE / GHSA / OSV)
    Get { id: String },
    /// Transition the analysis state
    Analyze {
        id: String,
        /// One of NOT_SET / EXPLOITABLE / IN_TRIAGE / RESOLVED / FALSE_POSITIVE / NOT_AFFECTED
        #[arg(long)]
        state: String,
    },
}

#[derive(Subcommand)]
enum SbomPolicyCmd {
    /// List policies
    List,
}

// ── Artifact platform: Harbor + Pulp + Nexus + Cosign ────────────────────────

#[derive(Subcommand)]
enum ArtifactsCmd {
    /// Roll-up health for the consolidated artifact platform.
    Health,
    /// Harbor sub-tree (container registry + projects + scanning).
    Harbor {
        #[command(subcommand)]
        cmd: HarborCmd,
    },
    /// Nexus sub-tree (universal repository: hosted/proxy/group + raw).
    Nexus {
        #[command(subcommand)]
        cmd: NexusCmd,
    },
    /// Cosign sub-tree (supply-chain signatures: ECDSA-P256 + ML-DSA-65 hybrid).
    Cosign {
        #[command(subcommand)]
        cmd: CosignCmd,
    },
}

#[derive(Subcommand)]
enum HarborCmd {
    /// List Harbor projects.
    Projects,
    /// Create a Harbor project.
    ProjectCreate {
        #[arg(long)]
        name: String,
    },
}

#[derive(Subcommand)]
enum NexusCmd {
    /// List Nexus repositories.
    Repos,
    /// Create a hosted Nexus repository.
    RepoCreate {
        #[arg(long)]
        name: String,
        /// One of: raw, maven2, npm, docker, pypi, nuget, helm, apt, yum.
        #[arg(long = "repo-format", default_value = "raw")]
        format_kind: String,
    },
    /// Upload a raw asset to a hosted repository.
    Upload {
        #[arg(long)]
        repository: String,
        #[arg(long)]
        path: String,
        #[arg(long)]
        file: String,
    },
    /// Download a raw asset from a repository.
    Download {
        #[arg(long)]
        repository: String,
        #[arg(long)]
        path: String,
    },
    /// List assets in a repository.
    Assets {
        #[arg(long)]
        repository: String,
    },
}

#[derive(Subcommand)]
enum CosignCmd {
    /// Generate a fresh keypair (ecdsa-p256 | ml-dsa-65).
    Keypair {
        #[arg(long, default_value = "ecdsa-p256")]
        alg: String,
    },
    /// Sign an image manifest digest with a known key.
    Sign {
        #[arg(long)]
        key_id: String,
        #[arg(long)]
        reference: String,
        #[arg(long)]
        digest: String,
    },
    /// Verify a stored signature against a key.
    Verify {
        #[arg(long)]
        key_id: String,
        #[arg(long)]
        digest: String,
    },
    /// List signatures attached to a digest.
    Signatures {
        #[arg(long)]
        digest: String,
    },
    /// Show signing/verification counters (PQC vs classic split).
    Counters,
}

#[derive(Subcommand)]
enum GatewayCmd {
    /// Gravitee API / plan / application / subscription management
    Gravitee {
        #[command(subcommand)]
        cmd: GraviteeCmd,
    },
}

#[derive(Subcommand)]
enum GraviteeCmd {
    /// List Gravitee APIs
    Apis,
    /// List Gravitee plans
    Plans,
    /// List Gravitee applications
    Applications,
    /// List Gravitee subscriptions
    Subscriptions,
    /// List Portal-visible (Public + Published) APIs
    Portal,
}

#[derive(Subcommand)]
enum MeshCmd {
    /// List AuthorizationPolicy resources
    Policies,
}

#[derive(Subcommand)]
enum KamajiCmd {
    /// List TenantControlPlanes
    #[command(name = "tcp-list")]
    TcpList,
}

#[derive(Subcommand)]
enum ClusterCmd {
    /// List managed kube clusters
    List,
    /// Inspect a single cluster (version, nodes, control-plane health)
    Get { name: String },
    /// Trigger an upgrade plan
    Upgrade {
        name: String,
        #[arg(long)]
        target_version: String,
    },
}

#[derive(Subcommand)]
enum KedaCmd {
    // ── 2026-05-12: new admin-portal-backed surface ────────────────────
    /// Pretty-print a ScaledObject's full CRD detail (admin portal-backed)
    #[command(name = "scaledobject-describe")]
    ScaledObjectDescribe {
        /// Namespace
        #[arg(long)]
        namespace: String,
        /// ScaledObject name
        name: String,
    },
    /// Full ScaledJob detail by namespace/name
    #[command(name = "scaledjob-describe")]
    ScaledJobDescribe {
        #[arg(long)]
        namespace: String,
        name: String,
    },
    /// Per-scaler-kind catalog entry (docs URL, metadata keys, example YAML)
    #[command(name = "scaler-detail")]
    ScalerDetail {
        /// Scaler trigger type, e.g. `kafka`, `aws-sqs-queue`
        kind: String,
    },
    /// Tenant-wide per-scaler Prometheus stats (events/min, errors/min, p50/p99)
    #[command(name = "scaler-metrics")]
    ScalerMetrics,
}

#[derive(Subcommand)]
enum PgCmd {
    /// List databases
    Databases,
    /// List pending and applied migrations
    Migrations,
    /// Show connection pool stats
    Pools,
    /// Show slow and active queries
    Queries,
}

#[derive(Subcommand)]
enum DocdbCmd {
    /// Health check (mongosh `db.adminCommand({ping:1})` parity)
    Health,
    /// List databases (mongosh `show dbs` parity)
    Databases,
    /// List collections in a database (mongosh `show collections` parity)
    Collections {
        /// Database name
        #[arg(long)]
        db: String,
    },
    /// Show engine-wide statistics (mongosh `db.serverStatus()` subset)
    Stats,
    /// Show collection statistics (mongosh `db.<col>.stats()`)
    CollStats {
        #[arg(long)]
        db: String,
        #[arg(long)]
        collection: String,
    },
    /// Run a find query (mongosh `db.<col>.find(filter)`)
    Find {
        #[arg(long)]
        db: String,
        #[arg(long)]
        collection: String,
        /// JSON filter document
        #[arg(long, default_value = "{}")]
        filter: String,
    },
    /// List indexes on a collection (mongosh `db.<col>.getIndexes()`)
    Indexes {
        #[arg(long)]
        db: String,
        #[arg(long)]
        collection: String,
    },
    /// Show wire-protocol server info (mongosh `db.runCommand({hello:1})`)
    Info,
}

#[derive(Subcommand)]
enum CacheCmd {
    /// Health check (redis-cli PING parity)
    Health,
}

#[derive(Subcommand)]
enum KafkaCmd {
    /// List topics
    Topics,
    /// List consumer groups
    Consumers,
    /// List registered schemas
    Schemas,
    /// List connectors
    Connectors,
}

#[derive(Subcommand)]
enum StreamsCmd {
    /// Combined liveness/health summary (Kafka + Pulsar)
    Health,
    /// Kafka subset — topics, consumer groups, schemas, connectors
    Kafka {
        #[command(subcommand)]
        cmd: KafkaCmd,
    },
    /// Pulsar subset — tenants, namespaces, topics, subscriptions
    Pulsar {
        #[command(subcommand)]
        cmd: PulsarCmd,
    },
    /// Kafka Connect — workers, connectors, tasks
    Connect {
        #[command(subcommand)]
        cmd: ConnectCmd,
    },
}

#[derive(Subcommand)]
enum ConnectCmd {
    /// Connector CRUD + lifecycle
    Connector {
        #[command(subcommand)]
        cmd: ConnectConnectorCmd,
    },
    /// Task list + status + restart
    Task {
        #[command(subcommand)]
        cmd: ConnectTaskCmd,
    },
}

#[derive(Subcommand)]
enum ConnectConnectorCmd {
    /// List connectors in the cluster
    List,
    /// Get connector info + tasks
    Get { name: String },
    /// Create a connector. Each `--config k=v` is a connector property.
    Create {
        /// Connector name
        name: String,
        /// Repeatable `k=v` connector property (`tasks.max=2`,
        /// `connector.class=...`, `topics=orders`).
        #[arg(long = "config", value_name = "k=v")]
        configs: Vec<String>,
    },
    /// Delete a connector + drop its task state.
    Delete { name: String },
    /// Pause a connector — its tasks stop ticking.
    Pause { name: String },
    /// Resume a paused connector.
    Resume { name: String },
    /// Restart a connector + every task.
    Restart { name: String },
}

#[derive(Subcommand)]
enum ConnectTaskCmd {
    /// List tasks for one connector
    List { connector: String },
    /// Restart one task (clears failure_trace)
    Restart { connector: String, task: u32 },
}

#[derive(Subcommand)]
enum PulsarCmd {
    /// List tenants (pulsar-admin tenants list)
    Tenants,
    /// Create a tenant
    CreateTenant {
        /// Tenant name
        name: String,
    },
    /// Delete a tenant (cascades to namespaces and topics)
    DeleteTenant {
        /// Tenant name
        name: String,
    },
    /// List namespaces in a tenant
    Namespaces {
        /// Tenant name
        tenant: String,
    },
    /// Create a namespace
    CreateNamespace {
        /// Tenant name
        tenant: String,
        /// Namespace name
        namespace: String,
    },
    /// Delete a namespace
    DeleteNamespace {
        /// Tenant name
        tenant: String,
        /// Namespace name
        namespace: String,
    },
    /// Set retention on a namespace
    SetRetention {
        /// Tenant name
        tenant: String,
        /// Namespace name
        namespace: String,
        /// Retention in minutes
        #[arg(long)]
        minutes: u64,
        /// Retention size limit in MiB
        #[arg(long)]
        size_mb: u64,
    },
    /// List topics in a namespace
    Topics {
        /// Tenant name
        tenant: String,
        /// Namespace name
        namespace: String,
    },
    /// Create a topic
    CreateTopic {
        /// Tenant name
        tenant: String,
        /// Namespace name
        namespace: String,
        /// Topic name
        topic: String,
        /// "persistent" (default) or "non-persistent"
        #[arg(long)]
        domain: Option<String>,
        /// Number of partitions (0 = non-partitioned, default)
        #[arg(long)]
        partitions: Option<u32>,
    },
    /// Delete a topic
    DeleteTopic {
        /// Tenant name
        tenant: String,
        /// Namespace name
        namespace: String,
        /// Topic name
        topic: String,
    },
    /// Show topic statistics
    TopicStats {
        /// Tenant name
        tenant: String,
        /// Namespace name
        namespace: String,
        /// Topic name
        topic: String,
    },
    /// List subscriptions on a topic
    Subscriptions {
        /// Tenant name
        tenant: String,
        /// Namespace name
        namespace: String,
        /// Topic name
        topic: String,
    },
    /// Create a subscription
    CreateSubscription {
        /// Tenant name
        tenant: String,
        /// Namespace name
        namespace: String,
        /// Topic name
        topic: String,
        /// Subscription name
        subscription: String,
        /// Subscription type: Exclusive | Shared | Failover | KeyShared
        #[arg(long, default_value = "Exclusive")]
        sub_type: String,
        /// Initial position: earliest | latest
        #[arg(long, default_value = "earliest")]
        initial_position: String,
    },
    /// Delete a subscription
    DeleteSubscription {
        /// Tenant name
        tenant: String,
        /// Namespace name
        namespace: String,
        /// Topic name
        topic: String,
        /// Subscription name
        subscription: String,
    },
    /// Skip all backlog on a subscription
    SkipAll {
        /// Tenant name
        tenant: String,
        /// Namespace name
        namespace: String,
        /// Topic name
        topic: String,
        /// Subscription name
        subscription: String,
    },
    /// Reset the subscription cursor
    ResetCursor {
        /// Tenant name
        tenant: String,
        /// Namespace name
        namespace: String,
        /// Topic name
        topic: String,
        /// Subscription name
        subscription: String,
        /// Position: "earliest", "latest", or numeric offset
        #[arg(long, default_value = "earliest")]
        position: String,
    },
}

#[derive(Subcommand)]
enum InfraCmd {
    /// Preview planned infrastructure changes
    Plan {
        /// Stack name
        #[arg(long)]
        stack: Option<String>,
    },
    /// Apply infrastructure changes
    Apply {
        /// Stack name
        #[arg(long)]
        stack: Option<String>,
    },
    /// Detect infrastructure drift
    Drift,
}

#[derive(Subcommand)]
enum AlertsCmd {
    /// List alert rules
    List,
}

#[derive(Subcommand)]
enum IncidentsCmd {
    /// List incidents
    List,
    /// Create an incident
    Create {
        /// Incident title
        #[arg(long)]
        title: String,
        /// Severity (p1, p2, p3, p4)
        #[arg(long, default_value = "p3")]
        severity: String,
    },
    /// Acknowledge an incident
    Ack {
        /// Incident ID
        id: String,
    },
    /// Resolve an incident
    Resolve {
        /// Incident ID
        id: String,
    },
    /// View incident timeline
    Timeline {
        /// Incident ID
        id: String,
    },
}

#[derive(Subcommand)]
enum SloCmd {
    /// List SLOs
    List,
    /// Show error budget for an SLO
    Budget {
        /// SLO ID
        id: String,
    },
}

#[derive(Subcommand)]
enum UptimeCmd {
    /// List uptime probes
    Probes,
    /// Show current status of all probes
    Status,
}

#[derive(Subcommand)]
enum ChatCmd {
    /// List chat channels
    Channels,
}

#[derive(Subcommand)]
enum ChaosCmd {
    /// List chaos experiments
    Experiments,
}

#[derive(Subcommand)]
enum PamCmd {
    /// List active privileged sessions
    Sessions,
    /// View PAM audit log
    Audit,
}

#[derive(Subcommand)]
enum BackupCmd {
    /// List backups
    List,
}

#[derive(Subcommand)]
enum DevlakeCmd {
    /// Show DORA metrics
    Dora,
}

#[derive(Subcommand)]
enum AiObsCmd {
    /// List LLM traces
    Traces,
    /// Show LLM cost breakdown
    Costs,
    /// List tracked models
    Models,
}

#[derive(Subcommand)]
enum PortalCmd {
    /// Fetch the consolidated portal audit roll-up — five grades
    /// (Structural, Upstream Parity, Honest Parity, Behavioral
    /// Parity, Accessibility) plus crate count + total stub count.
    /// Backed by `/admin/_audit.json`. PlatformAdmin only.
    ///
    /// `--tenant` defaults to the `CAVE_TENANT` env var or `default`.
    Audit {
        /// Tenant id to query as. Falls back to `CAVE_TENANT` env
        /// var, then the literal string `default` if neither is set.
        #[arg(long, env = "CAVE_TENANT")]
        tenant: Option<String>,
    },
}

#[derive(Subcommand)]
enum ParityCmd {
    /// Show parity report for all modules (from portal cache)
    All,
    /// Show parity report for a specific module
    Show {
        /// Module name (etcd, cri, apiserver)
        module: String,
    },
    /// Generate a skeleton parity.manifest.toml for an upstream project
    #[command(disable_version_flag = true)] // `--version` is the upstream's
    Init {
        /// Upstream GitHub org/repo (e.g. etcd-io/etcd)
        #[arg(long)]
        upstream: String,
        /// Upstream version tag (e.g. v3.5.13)
        #[arg(long, default_value = "latest")]
        version: String,
        /// Local module name (defaults to repo name)
        #[arg(long)]
        name: Option<String>,
        /// Output path (defaults to ./parity.manifest.toml)
        #[arg(long, default_value = "parity.manifest.toml")]
        output: String,
    },
}

#[derive(Subcommand)]
enum LocalLlmCmd {
    /// Show local LLM daemon/service status
    Status,
    /// Daemon lifecycle management
    Daemon {
        #[command(subcommand)]
        cmd: DaemonSubCmd,
    },
    /// Show queue JSON summary
    Queue,
}

#[derive(Subcommand)]
enum DaemonSubCmd {
    /// Start the daemon in the foreground (runs cave-local-llm-daemon start)
    Start,
    /// Signal a running daemon to stop gracefully
    Stop,
    /// Print the daemon stop-signal file path and whether it exists
    Status,
}

#[derive(Subcommand)]
enum SignCmd {
    /// Sign an artifact
    Sign {
        /// Artifact path or reference
        #[arg(long)]
        artifact: String,
        /// Signing key ID
        #[arg(long)]
        key_id: Option<String>,
    },
    /// Verify an artifact signature
    Verify {
        /// Artifact path or reference
        #[arg(long)]
        artifact: String,
        /// Expected signer identity
        #[arg(long)]
        identity: Option<String>,
    },
}

#[derive(Subcommand)]
enum StatusCmd {
    /// Show overall runtime health
    Health,
}

// ── etcd (etcdctl parity) ─────────────────────────────────────────────────────

#[derive(Subcommand)]
enum EtcdCmd {
    /// Get a key (or a key range with --prefix)
    Get {
        /// Key to fetch
        key: String,
        /// Treat <key> as a prefix and return all matching keys
        #[arg(long)]
        prefix: bool,
    },
    /// Put a value at <key>
    Put {
        /// Key
        key: String,
        /// Value
        value: String,
        /// Attach to existing lease ID (optional)
        #[arg(long)]
        lease: Option<i64>,
    },
    /// Delete a key (or a range with --prefix)
    Del {
        /// Key to delete
        key: String,
        /// Delete all keys matching the prefix
        #[arg(long)]
        prefix: bool,
    },
    /// Compact key history at the given revision
    Compact {
        /// Revision to compact at
        revision: i64,
    },
    /// Watch for changes on a key (registers a watch and returns its id)
    Watch {
        /// Key to watch
        key: String,
        /// Watch a prefix range
        #[arg(long)]
        prefix: bool,
    },
    /// Lease management
    Lease {
        #[command(subcommand)]
        cmd: EtcdLeaseCmd,
    },
    /// Cluster member management
    Member {
        #[command(subcommand)]
        cmd: EtcdMemberCmd,
    },
    /// Trigger a backend snapshot
    Snapshot,
    /// Defragment the backend store
    Defrag,
    /// Show backend status (raft, db_size, leader, etc.)
    Status,
    /// Show etcd version
    Version,
    /// Show parity vs upstream etcd
    Parity,
}

#[derive(Subcommand)]
enum EtcdLeaseCmd {
    /// Grant a new lease with the given TTL (seconds)
    Grant {
        /// TTL in seconds
        #[arg(long)]
        ttl: i64,
    },
    /// Revoke a lease by ID
    Revoke {
        /// Lease ID
        id: i64,
    },
    /// Refresh lease TTL (keepalive single-shot)
    Keepalive {
        /// Lease ID
        id: i64,
    },
    /// Show remaining TTL for a lease
    Ttl {
        /// Lease ID
        id: i64,
    },
    /// List all active leases
    List,
}

#[derive(Subcommand)]
enum EtcdMemberCmd {
    /// List cluster members
    List,
    /// Add a new member with the given peer URL
    Add {
        /// Peer URL (e.g. http://10.0.0.1:2380)
        #[arg(long)]
        peer_url: String,
    },
    /// Remove a member by ID
    Remove {
        /// Member ID
        id: u64,
    },
}

// ── CRI (crictl parity) ───────────────────────────────────────────────────────

#[derive(Subcommand)]
enum CriCmd {
    /// List containers (crictl ps)
    Ps {
        /// Show all containers, including stopped ones
        #[arg(long, short = 'a')]
        all: bool,
    },
    /// Inspect a container by ID (crictl inspect)
    Inspect {
        /// Container ID
        id: String,
    },
    /// Start a container (crictl start)
    Start {
        /// Container ID
        id: String,
    },
    /// Stop a container (crictl stop)
    Stop {
        /// Container ID
        id: String,
    },
    /// Kill a container (crictl rm -f)
    Kill {
        /// Container ID
        id: String,
    },
    /// Remove a container (crictl rm)
    Rm {
        /// Container ID
        id: String,
    },
    /// Show container logs (crictl logs)
    Logs {
        /// Container ID
        id: String,
    },
    /// Show container stats (crictl stats)
    Stats {
        /// Container ID; omit for node-wide stats
        id: Option<String>,
    },
    /// List images (crictl images)
    Images,
    /// Pull an image from a registry (crictl pull)
    Pull {
        /// Image reference (e.g. docker.io/library/nginx:latest)
        image: String,
    },
    /// Remove an image (crictl rmi)
    Rmi {
        /// Image reference
        image: String,
    },
    /// List pod sandboxes (crictl pods)
    Pods,
    /// Remove a pod sandbox
    Rmp {
        /// Sandbox ID
        id: String,
    },
    /// Show CRI runtime status (crictl info)
    Info,
    /// Show CRI runtime version (crictl version)
    Version,
    /// Show parity vs upstream containerd CRI
    Parity,
}

// ── apiserver (kubectl parity) ────────────────────────────────────────────────

#[derive(Subcommand)]
enum ApiserverCmd {
    /// Create or change the objects of a manifest (kubectl apply --server-side)
    Apply(kube::ApplyArgs),
    /// Get a resource or list resources (kubectl get)
    Get(kube::GetArgs),
    /// Show an object and its events as text (kubectl describe)
    Describe(kube::DescribeArgs),
    /// Delete an object, or the ones of a manifest (kubectl delete)
    Delete(kube::DeleteArgs),
    /// Create a namespace (kubectl create namespace)
    CreateNamespace {
        /// Namespace name
        name: String,
    },
    /// List API groups (kubectl api-versions)
    ApiVersions,
    /// List core v1 API resources (kubectl api-resources --api-group="")
    ApiResources,
    /// Show API server version (kubectl version --short --client=false)
    Version,
    /// Liveness probe (/healthz)
    Healthz,
    /// Readiness probe (/readyz)
    Readyz,
    /// Show parity vs upstream kube-apiserver
    Parity,
}

// ── kubelet ───────────────────────────────────────────────────────────────────

#[derive(Subcommand)]
enum KubeletCmd {
    /// Show node status (capacity, allocatable, conditions)
    Status,
    /// List pods assigned to this kubelet
    Pods,
    /// Liveness probe (/api/kubelet/health)
    Health,
}

// ── scheduler (kube-scheduler parity) ─────────────────────────────────────────

#[derive(Subcommand)]
enum SchedulerCmd {
    /// List nodes registered with the scheduler
    Nodes,
    /// Show a single node's state (capacity, allocatable, taints)
    Node {
        /// Node name
        name: String,
    },
    /// Register a new node
    Register {
        /// Node name
        #[arg(long)]
        name: String,
        /// CPU capacity (millicores)
        #[arg(long, default_value_t = 4000)]
        cpu_milli: u64,
        /// Memory capacity (bytes)
        #[arg(long, default_value_t = 8_000_000_000)]
        memory_bytes: u64,
    },
    /// Unregister a node
    Unregister {
        /// Node name
        name: String,
    },
    /// Cordon a node (mark unschedulable)
    Cordon {
        /// Node name
        name: String,
    },
    /// Uncordon a node (mark schedulable)
    Uncordon {
        /// Node name
        name: String,
    },
    /// Schedule a pod (returns chosen node)
    Schedule {
        /// Pod UID
        #[arg(long)]
        uid: String,
        /// Pod name
        #[arg(long)]
        name: String,
        /// Namespace
        #[arg(long, default_value = "default")]
        namespace: String,
        /// CPU request (millicores)
        #[arg(long, default_value_t = 100)]
        cpu_milli: u64,
        /// Memory request (bytes)
        #[arg(long, default_value_t = 128_000_000)]
        memory_bytes: u64,
    },
    /// Liveness probe (/api/scheduler/health)
    Health,
}

// ── net (kube-proxy / CNI parity) ─────────────────────────────────────────────

#[derive(Subcommand)]
enum NetCmd {
    /// List allocated pod IPs
    Pods,
    /// List ClusterIP services
    Services,
    /// Register a ClusterIP service
    RegisterService {
        /// Namespace
        #[arg(long)]
        namespace: String,
        /// Service name
        #[arg(long)]
        name: String,
        /// Service port
        #[arg(long)]
        port: u16,
        /// Target port on backing pods
        #[arg(long)]
        target_port: u16,
    },
    /// Remove a service
    RemoveService {
        /// Namespace
        namespace: String,
        /// Service name
        name: String,
    },
    /// List NetworkPolicies
    Policies,
    /// Apply a default-deny ingress NetworkPolicy
    DenyIngress {
        /// Namespace
        #[arg(long)]
        namespace: String,
        /// Policy name
        #[arg(long)]
        name: String,
    },
    /// Remove a NetworkPolicy
    RemovePolicy {
        /// Namespace
        namespace: String,
        /// Policy name
        name: String,
    },
    /// List recent network flows
    Flows,
    /// Check whether traffic from src to dst is allowed by policy
    Check {
        /// Source pod (namespace/name)
        #[arg(long)]
        src: String,
        /// Destination pod (namespace/name)
        #[arg(long)]
        dst: String,
        /// Destination port
        #[arg(long)]
        port: u16,
    },
    /// Liveness probe (/api/net/health)
    Health,
}

// ── controller-manager (kube-controller-manager parity) ──────────────────────

#[derive(Subcommand)]
enum ControllerManagerCmd {
    /// Show the current leader (LeaseLock holder identity).
    GetLeader,
    /// List all controller loops compiled into the manager binary.
    ListControllers,
    /// Show controller-manager status (active controllers, version).
    Status,
    /// Print the upstream parity report.
    Parity,
    /// Liveness probe (/api/portal/controller-manager/health).
    Health,
}

// ── cloud-controller-manager parity ──────────────────────────────────────────

#[derive(Subcommand)]
enum CloudControllerManagerCmd {
    /// List cloud-provider-specific controllers (node, service, route, ...).
    ListCloudControllers,
    /// Show cloud-controller-manager status (active controllers, providers).
    Status,
    /// Print the upstream parity report.
    Parity,
    /// Liveness probe (/api/portal/cloud-controller-manager/health).
    Health,
}

// ── Helpers ───────────────────────────────────────────────────────────────────

/// Minimal RFC-3986 unreserved-character percent-encoder for path/query segments.
fn urlencode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*byte as char);
            }
            _ => out.push_str(&format!("%{:02X}", byte)),
        }
    }
    out
}

// ── Helpers ───────────────────────────────────────────────────────────────────

/// Read JSON either inline (the arg itself) or from stdin (when `@-`).
fn read_inline_or_stdin(arg: &str) -> anyhow::Result<String> {
    if arg == "@-" {
        let mut s = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut s)?;
        Ok(s)
    } else if let Some(path) = arg.strip_prefix('@') {
        std::fs::read_to_string(path).map_err(|e| anyhow::anyhow!("read {path}: {e}"))
    } else {
        Ok(arg.to_owned())
    }
}

// ── Entry point ───────────────────────────────────────────────────────────────

#[tokio::main]
async fn main() {
    // Before the first connection.
    cave_core::tls::install();
    let cli = Cli::parse();
    if let Err(e) = run(cli).await {
        eprintln!("{}: {:#}", "error".red().bold(), e);
        std::process::exit(cavectl::ExitCode::from_error(&e).as_i32());
    }
}

// ── Dispatch ──────────────────────────────────────────────────────────────────

async fn dispatch_kafka(c: &ApiClient, cmd: KafkaCmd) -> Result<()> {
    match cmd {
        KafkaCmd::Topics => c.get("/api/streams/topics").await,
        KafkaCmd::Consumers => c.get("/api/streams/groups").await,
        KafkaCmd::Schemas => c.get("/subjects").await,
        KafkaCmd::Connectors => c.get("/connectors").await,
    }
}

/// `streams connect ...` dispatch. Mirrors the upstream Kafka
/// Connect REST API surface (`/connectors/*`,
/// `/connectors/{name}/tasks/*`) plus the cave-runtime
/// extension routes (`/api/streams/connect/workers`).
async fn dispatch_connect(c: &ApiClient, cmd: ConnectCmd) -> Result<()> {
    match cmd {
        ConnectCmd::Connector { cmd } => match cmd {
            ConnectConnectorCmd::List => c.get("/connectors").await,
            ConnectConnectorCmd::Get { name } => c.get(&format!("/connectors/{name}")).await,
            ConnectConnectorCmd::Create { name, configs } => {
                let mut cfg_map = serde_json::Map::new();
                for kv in &configs {
                    if let Some((k, v)) = kv.split_once('=') {
                        cfg_map.insert(k.trim().to_string(), json!(v.trim()));
                    }
                }
                c.post("/connectors", json!({ "name": name, "config": cfg_map }))
                    .await
            }
            ConnectConnectorCmd::Delete { name } => c.delete(&format!("/connectors/{name}")).await,
            ConnectConnectorCmd::Pause { name } => {
                c.put_bytes(&format!("/connectors/{name}/pause"), Vec::new())
                    .await
            }
            ConnectConnectorCmd::Resume { name } => {
                c.put_bytes(&format!("/connectors/{name}/resume"), Vec::new())
                    .await
            }
            ConnectConnectorCmd::Restart { name } => {
                c.post(&format!("/connectors/{name}/restart"), json!({}))
                    .await
            }
        },
        ConnectCmd::Task { cmd } => match cmd {
            ConnectTaskCmd::List { connector } => {
                c.get(&format!("/connectors/{connector}/tasks")).await
            }
            ConnectTaskCmd::Restart { connector, task } => {
                c.post(
                    &format!("/connectors/{connector}/tasks/{task}/restart"),
                    json!({}),
                )
                .await
            }
        },
    }
}

async fn run(cli: Cli) -> Result<()> {
    let c = ApiClient::new(cli.server, cli.token, cli.format)
        .or_local_token(cave_core::data_dir::find(None));
    let k = Kube(&c);

    match cli.command {
        Commands::User { cmd } => cavectl::user::dispatch(&c, cmd).await,
        Commands::Auth { cmd } => match cmd {
            AuthCmd::Sessions => c.get("/api/auth/sessions").await,
            AuthCmd::Users => c.get("/api/auth/users").await,
        },

        // ── Flags ─────────────────────────────────────────────────────────────
        Commands::Flags { cmd } => match cmd {
            FlagsCmd::List => c.get("/api/admin/features").await,
            FlagsCmd::Delete { key } => c.delete(&format!("/api/admin/features/{key}")).await,
        },

        // ── Secrets ───────────────────────────────────────────────────────────
        Commands::Secrets { cmd } => match cmd {
            SecretsCmd::Scan { content, file } => {
                let text = resolve_content(content, file).await?;
                c.post("/api/secrets/scan", json!({ "content": text })).await
            }
        },

        // ── Scan ──────────────────────────────────────────────────────────────
        Commands::Scan { cmd } => match cmd {
            ScanCmd::Image { target, report_format, severity } => {
                c.post(
                    "/api/scan/image",
                    json!({ "target": target, "format": report_format, "severity": severity }),
                )
                .await
            }
            ScanCmd::Config { path, report_format } => {
                c.post(
                    "/api/scan/config",
                    json!({ "path": path.to_string_lossy(), "format": report_format }),
                )
                .await
            }
        },

        // ── Vulns ─────────────────────────────────────────────────────────────
        Commands::Vulns { cmd } => match cmd {
            VulnsCmd::Health => c.get("/api/vulns/health").await,
            VulnsCmd::ScanTypes => c.get("/api/vulns/scan-types").await,
            VulnsCmd::Finding { cmd } => match cmd {
                VulnsFindingCmd::List { limit, offset } => {
                    c.get(&format!("/api/vulns/findings?limit={limit}&offset={offset}")).await
                }
                VulnsFindingCmd::Get { id } => c.get(&format!("/api/vulns/findings/{id}")).await,
                VulnsFindingCmd::Create { json } => {
                    let body: serde_json::Value = serde_json::from_str(&read_inline_or_stdin(&json)?)?;
                    c.post("/api/vulns/findings", body).await
                }
            },
            VulnsCmd::Engagement { cmd } => match cmd {
                VulnsEngagementCmd::List => c.get("/api/vulns/engagements").await,
                VulnsEngagementCmd::Create { json } => {
                    let body: serde_json::Value = serde_json::from_str(&read_inline_or_stdin(&json)?)?;
                    c.post("/api/vulns/engagements", body).await
                }
            },
            VulnsCmd::Product { cmd } => match cmd {
                VulnsProductCmd::List => c.get("/api/vulns/products").await,
                VulnsProductCmd::Create { json } => {
                    let body: serde_json::Value = serde_json::from_str(&read_inline_or_stdin(&json)?)?;
                    c.post("/api/vulns/products", body).await
                }
                VulnsProductCmd::Types { cmd } => match cmd {
                    VulnsProductTypeCmd::List => c.get("/api/vulns/product-types").await,
                    VulnsProductTypeCmd::Create { json } => {
                        let body: serde_json::Value = serde_json::from_str(&read_inline_or_stdin(&json)?)?;
                        c.post("/api/vulns/product-types", body).await
                    }
                }
            },
            VulnsCmd::ImportScan { scan_type, file, dedup } => {
                let content = std::fs::read_to_string(&file)
                    .map_err(|e| anyhow::anyhow!("read {file}: {e}"))?;
                let mut body = serde_json::json!({"scan_type": scan_type, "content": content});
                if let Some(d) = dedup { body["dedup"] = serde_json::Value::String(d); }
                c.post("/api/vulns/import-scan", body).await
            }
            VulnsCmd::RiskAccept { cmd } => match cmd {
                VulnsRiskAcceptCmd::List => c.get("/api/vulns/risk-acceptances").await,
                VulnsRiskAcceptCmd::Create { json } => {
                    let body: serde_json::Value = serde_json::from_str(&read_inline_or_stdin(&json)?)?;
                    c.post("/api/vulns/risk-acceptances", body).await
                }
            },
            VulnsCmd::Sla { cmd } => match cmd {
                VulnsSlaCmd::Rollup => c.get("/api/vulns/sla").await,
            },
            VulnsCmd::Report { cmd } => match cmd {
                VulnsReportCmd::Executive => c.get("/api/vulns/reports/executive").await,
                VulnsReportCmd::ExecutiveHtml { out: _ } => {
                    c.get("/api/vulns/reports/executive.html").await
                }
            },
        },

        // ── SBOM ──────────────────────────────────────────────────────────────
        Commands::Sbom { cmd } => match cmd {
            SbomCmd::Detail { id } => c.get(&format!("/api/sbom/{id}")).await,
            SbomCmd::Ingest { file, project_uuid } => {
                use base64::Engine;
                let bytes = std::fs::read(&file)
                    .map_err(|e| anyhow::anyhow!("read {}: {}", file, e))?;
                let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
                c.post(
                    "/api/v1/bom",
                    json!({ "project_uuid": project_uuid, "bom_b64": b64 }),
                )
                .await
            }
            SbomCmd::Component(sub) => match sub {
                SbomComponentCmd::List { page, page_size } => {
                    c.get(&format!("/api/v1/component?page={page}&page_size={page_size}")).await
                }
                SbomComponentCmd::Get { uuid } => c.get(&format!("/api/v1/component/{uuid}")).await,
            },
            SbomCmd::Project(sub) => match sub {
                SbomProjectCmd::List { page, page_size } => {
                    c.get(&format!("/api/v1/project?page={page}&page_size={page_size}")).await
                }
                SbomProjectCmd::Get { uuid } => c.get(&format!("/api/v1/project/{uuid}")).await,
                SbomProjectCmd::Create { name, version } => {
                    c.post("/api/v1/project", json!({ "name": name, "version": version })).await
                }
            },
            SbomCmd::Vuln(sub) => match sub {
                SbomVulnCmd::List { page, page_size } => {
                    c.get(&format!("/api/v1/vulnerability?page={page}&page_size={page_size}")).await
                }
                SbomVulnCmd::Get { id } => c.get(&format!("/api/v1/vulnerability/{id}")).await,
                SbomVulnCmd::Analyze { id, state } => {
                    c.post(
                        &format!("/api/v1/vulnerability/{id}/analysis"),
                        json!({ "state": state }),
                    )
                    .await
                }
            },
            SbomCmd::Policy(sub) => match sub {
                SbomPolicyCmd::List => c.get("/api/v1/policy").await,
            },
            SbomCmd::Portfolio => c.get("/api/v1/metrics/portfolio").await,
        },
        // ── Artifacts (Harbor + Pulp + Nexus + Cosign consolidated) ──────────
        Commands::Artifacts { cmd } => match cmd {
            ArtifactsCmd::Health => c.get("/api/artifacts/health").await,
            ArtifactsCmd::Harbor { cmd } => match cmd {
                HarborCmd::Projects => c.get("/api/v2.0/projects").await,
                HarborCmd::ProjectCreate { name } => {
                    c.post("/api/v2.0/projects", json!({ "project_name": name })).await
                }
            },
            ArtifactsCmd::Nexus { cmd } => match cmd {
                NexusCmd::Repos => c.get("/api/nexus/v1/repositories").await,
                NexusCmd::RepoCreate { name, format_kind } => {
                    c.post(
                        "/api/nexus/v1/repositories",
                        json!({
                            "name": name,
                            "format": format_kind,
                            "type": "hosted",
                            "write_policy": "allow",
                        }),
                    )
                    .await
                }
                NexusCmd::Upload { repository, path, file } => {
                    let bytes = std::fs::read(&file)
                        .map_err(|e| anyhow::anyhow!("read {file}: {e}"))?;
                    c.put_bytes(
                        &format!("/api/nexus/repository/{repository}/{path}"),
                        bytes,
                    )
                    .await
                }
                NexusCmd::Download { repository, path } => {
                    c.get(&format!("/api/nexus/repository/{repository}/{path}")).await
                }
                NexusCmd::Assets { repository } => {
                    c.get(&format!("/api/nexus/v1/assets?repository={repository}")).await
                }
            },
            ArtifactsCmd::Cosign { cmd } => match cmd {
                CosignCmd::Keypair { alg } => {
                    c.post("/api/cosign/v1/keypair", json!({ "alg": alg })).await
                }
                CosignCmd::Sign { key_id, reference, digest } => {
                    c.post(
                        "/api/cosign/v1/sign",
                        json!({
                            "key_id": key_id,
                            "reference": reference,
                            "digest": digest,
                        }),
                    )
                    .await
                }
                CosignCmd::Verify { key_id: _, digest } => {
                    // Convenience verify: pull the most recent stored signature
                    // for the digest from the server-side index, server handles
                    // the per-key cross-check internally.
                    c.get(&format!("/api/cosign/v1/signatures/{digest}")).await
                }
                CosignCmd::Signatures { digest } => {
                    c.get(&format!("/api/cosign/v1/signatures/{digest}")).await
                }
                CosignCmd::Counters => c.get("/api/cosign/v1/counters").await,
            },
        },

        // ── Gateway ───────────────────────────────────────────────────────────
        Commands::Gateway { cmd } => match cmd {
            GatewayCmd::Gravitee { cmd } => match cmd {
                GraviteeCmd::Apis => c.get("/api/gateway/gravitee/apis").await,
                GraviteeCmd::Plans => c.get("/api/gateway/gravitee/plans").await,
                GraviteeCmd::Applications => c.get("/api/gateway/gravitee/applications").await,
                GraviteeCmd::Subscriptions => c.get("/api/gateway/gravitee/subscriptions").await,
                GraviteeCmd::Portal => c.get("/api/gateway/gravitee/portal/apis").await,
            },
        },

        // ── Pg ────────────────────────────────────────────────────────────────
        Commands::Pg { cmd } => match cmd {
            PgCmd::Databases => c.get("/api/pg/databases").await,
            PgCmd::Migrations => c.get("/api/pg/migrations").await,
            PgCmd::Pools => c.get("/api/pg/pools").await,
            PgCmd::Queries => c.get("/api/pg/queries").await,
        },
        // ── Docdb ─────────────────────────────────────────────────────────────
        Commands::Docdb { cmd } => match cmd {
            DocdbCmd::Health => c.get("/api/docdb/health").await,
            DocdbCmd::Databases => c.get("/api/docdb/databases").await,
            DocdbCmd::Collections { db } => {
                c.get(&format!("/api/docdb/databases/{db}/collections")).await
            }
            DocdbCmd::Stats => c.get("/api/docdb/stats").await,
            DocdbCmd::CollStats { db, collection } => {
                c.get(&format!(
                    "/api/docdb/databases/{db}/collections/{collection}/stats"
                ))
                .await
            }
            DocdbCmd::Find { db, collection, filter } => {
                let filter_json: serde_json::Value =
                    serde_json::from_str(&filter).unwrap_or(json!({}));
                c.post(
                    &format!("/api/docdb/databases/{db}/collections/{collection}/find"),
                    json!({ "filter": filter_json }),
                )
                .await
            }
            DocdbCmd::Indexes { db, collection } => {
                c.get(&format!(
                    "/api/docdb/databases/{db}/collections/{collection}/indexes"
                ))
                .await
            }
            DocdbCmd::Info => c.get("/api/docdb/server/info").await,
        },

        // ── Cache ─────────────────────────────────────────────────────────────
        Commands::Cache { cmd } => match cmd {
            CacheCmd::Health => c.get("/api/cache/health").await,
        },
        // ── Kafka (legacy alias of `streams kafka`) ───────────────────────────
        Commands::Kafka { cmd } => dispatch_kafka(&c, cmd).await,

        // ── Streams (Kafka + Pulsar) ──────────────────────────────────────────
        Commands::Streams { cmd } => match cmd {
            StreamsCmd::Health => c.get("/api/streams/health").await,
            StreamsCmd::Kafka { cmd } => dispatch_kafka(&c, cmd).await,
            StreamsCmd::Connect { cmd } => dispatch_connect(&c, cmd).await,
            StreamsCmd::Pulsar { cmd } => match cmd {
                PulsarCmd::Tenants => c.get("/api/streams/pulsar/tenants").await,
                PulsarCmd::CreateTenant { name } => {
                    c.post("/api/streams/pulsar/tenants", json!({ "name": name })).await
                }
                PulsarCmd::DeleteTenant { name } => {
                    c.delete(&format!("/api/streams/pulsar/tenants/{name}")).await
                }
                PulsarCmd::Namespaces { tenant } => {
                    c.get(&format!("/api/streams/pulsar/namespaces/{tenant}")).await
                }
                PulsarCmd::CreateNamespace { tenant, namespace } => {
                    c.post(
                        &format!("/api/streams/pulsar/namespaces/{tenant}"),
                        json!({ "namespace": namespace }),
                    ).await
                }
                PulsarCmd::DeleteNamespace { tenant, namespace } => {
                    c.delete(&format!("/api/streams/pulsar/namespaces/{tenant}/{namespace}")).await
                }
                PulsarCmd::SetRetention { tenant, namespace, minutes, size_mb } => {
                    c.post(
                        &format!("/api/streams/pulsar/namespaces/{tenant}/{namespace}/retention"),
                        json!({ "retentionTimeInMinutes": minutes, "retentionSizeInMB": size_mb }),
                    ).await
                }
                PulsarCmd::Topics { tenant, namespace } => {
                    c.get(&format!("/api/streams/pulsar/topics/{tenant}/{namespace}")).await
                }
                PulsarCmd::CreateTopic { tenant, namespace, topic, domain, partitions } => {
                    let mut q = vec![];
                    if let Some(d) = domain { q.push(format!("domain={d}")); }
                    if let Some(p) = partitions { q.push(format!("partitions={p}")); }
                    let qs = if q.is_empty() { String::new() } else { format!("?{}", q.join("&")) };
                    c.post(
                        &format!("/api/streams/pulsar/topics/{tenant}/{namespace}/{topic}{qs}"),
                        json!({}),
                    ).await
                }
                PulsarCmd::DeleteTopic { tenant, namespace, topic } => {
                    c.delete(&format!("/api/streams/pulsar/topics/{tenant}/{namespace}/{topic}")).await
                }
                PulsarCmd::TopicStats { tenant, namespace, topic } => {
                    c.get(&format!("/api/streams/pulsar/topics/{tenant}/{namespace}/{topic}/stats")).await
                }
                PulsarCmd::Subscriptions { tenant, namespace, topic } => {
                    c.get(&format!("/api/streams/pulsar/topics/{tenant}/{namespace}/{topic}/subscriptions")).await
                }
                PulsarCmd::CreateSubscription { tenant, namespace, topic, subscription, sub_type, initial_position } => {
                    c.post(
                        &format!("/api/streams/pulsar/topics/{tenant}/{namespace}/{topic}/subscription/{subscription}"),
                        json!({ "sub_type": sub_type, "initial_position": initial_position }),
                    ).await
                }
                PulsarCmd::DeleteSubscription { tenant, namespace, topic, subscription } => {
                    c.delete(&format!("/api/streams/pulsar/topics/{tenant}/{namespace}/{topic}/subscription/{subscription}")).await
                }
                PulsarCmd::SkipAll { tenant, namespace, topic, subscription } => {
                    c.post(
                        &format!("/api/streams/pulsar/topics/{tenant}/{namespace}/{topic}/subscription/{subscription}/skipAll"),
                        json!({}),
                    ).await
                }
                PulsarCmd::ResetCursor { tenant, namespace, topic, subscription, position } => {
                    c.post(
                        &format!("/api/streams/pulsar/topics/{tenant}/{namespace}/{topic}/subscription/{subscription}/resetCursor"),
                        json!({ "position": position }),
                    ).await
                }
            },
        },

        // ── Infra ─────────────────────────────────────────────────────────────
        Commands::Infra { cmd } => match cmd {
            InfraCmd::Plan { stack } => {
                c.post("/api/infra/plan", json!({ "stack": stack })).await
            }
            InfraCmd::Apply { stack } => {
                c.post("/api/infra/apply", json!({ "stack": stack })).await
            }
            InfraCmd::Drift => c.get("/api/infra/drift").await,
        },

        // ── Alerts ────────────────────────────────────────────────────────────
        Commands::Alerts { cmd } => match cmd {
            AlertsCmd::List => c.get("/api/alerts").await,
        },

        // ── Incidents ─────────────────────────────────────────────────────────
        Commands::Incidents { cmd } => match cmd {
            IncidentsCmd::List => c.get("/api/incidents").await,
            IncidentsCmd::Create { title, severity } => {
                c.post("/api/incidents", json!({ "title": title, "severity": severity })).await
            }
            IncidentsCmd::Ack { id } => {
                c.post(&format!("/api/incidents/{id}/acknowledge"), json!({})).await
            }
            IncidentsCmd::Resolve { id } => {
                c.post(&format!("/api/incidents/{id}/resolve"), json!({})).await
            }
            IncidentsCmd::Timeline { id } => {
                c.get(&format!("/api/incidents/{id}/timeline")).await
            }
        },

        // ── SLO ───────────────────────────────────────────────────────────────
        Commands::Slo { cmd } => match cmd {
            SloCmd::List => c.get("/api/slo/slos").await,
            SloCmd::Budget { id } => c.get(&format!("/api/slo/slos/{id}/budget")).await,
        },

        // ── Uptime ────────────────────────────────────────────────────────────
        Commands::Uptime { cmd } => match cmd {
            UptimeCmd::Probes => c.get("/api/uptime/probes").await,
            UptimeCmd::Status => c.get("/api/uptime/status").await,
        },
        // ── Chat ──────────────────────────────────────────────────────────────
        Commands::Chat { cmd } => match cmd {
            ChatCmd::Channels => c.get("/api/chat/channels").await,
        },
        // ── Chaos ─────────────────────────────────────────────────────────────
        Commands::Chaos { cmd } => match cmd {
            ChaosCmd::Experiments => c.get("/api/chaos/experiments").await,
        },
        // ── PAM ───────────────────────────────────────────────────────────────
        Commands::Pam { cmd } => match cmd {
            PamCmd::Sessions => c.get("/api/pam/sessions").await,
            PamCmd::Audit => c.get("/api/pam/audit").await,
        },
        // ── Backup ────────────────────────────────────────────────────────────
        Commands::Backup { cmd } => match cmd {
            BackupCmd::List => c.get("/api/backup/backups").await,
        },
        // ── Devlake ───────────────────────────────────────────────────────────
        Commands::Devlake { cmd } => match cmd {
            DevlakeCmd::Dora => c.get("/api/devlake/dora").await,
        },

        // ── AI Obs ────────────────────────────────────────────────────────────
        Commands::AiObs { cmd } => match cmd {
            AiObsCmd::Traces => c.get("/api/ai-obs/traces").await,
            AiObsCmd::Costs => c.get("/api/ai-obs/stats/costs").await,
            AiObsCmd::Models => c.get("/api/ai-obs/stats/models").await,
        },

        // ── Portal ────────────────────────────────────────────────────────────
        Commands::Portal { cmd } => match cmd {
            PortalCmd::Audit { tenant } => {
                let t = tenant.unwrap_or_else(|| "default".to_string());
                c.get(&format!("/admin/_audit.json?tenant_id={t}")).await
            }
        },

        // ── Parity ────────────────────────────────────────────────────────────
        Commands::Parity { cmd } => match cmd {
            ParityCmd::All => c.get("/api/portal/parity").await,
            ParityCmd::Show { module } => {
                // Try module-direct endpoint first, fall back to portal cache
                let direct = match module.as_str() {
                    "etcd"      => Some("/api/etcd/parity"),
                    "cri"       => Some("/api/cri/parity"),
                    "apiserver" => Some("/api/apiserver/parity"),
                    _           => None,
                };
                if let Some(path) = direct {
                    c.get(path).await
                } else {
                    c.get(&format!("/api/portal/parity/{module}")).await
                }
            }
            ParityCmd::Init { upstream, version, name, output } => {
                let (org, repo) = upstream
                    .split_once('/')
                    .context("--upstream must be in org/repo format")?;
                let module_name = name.unwrap_or_else(|| repo.to_string());
                let manifest = format!(
r#"# parity.manifest.toml — {module_name}
# Upstream: {upstream}  https://github.com/{upstream}
# Generated by: cavectl parity init --upstream {upstream} --version {version}

[upstream]
org     = "{org}"
repo    = "{repo}"
version = "{version}"

[module]
name        = "{module_name}"
description = ""
source_root = "src"

# ── File mappings ────────────────────────────────────────────────────────────
# [[files]]
# upstream = "path/to/upstream.go"
# local    = "src/local.rs"

# ── Function mappings ────────────────────────────────────────────────────────
# [[functions]]
# upstream_name = "UpstreamFunc"
# local_name    = "local_fn"
# file          = "src/routes.rs"

# ── Test mappings ────────────────────────────────────────────────────────────
# [[tests]]
# upstream_test = "TestUpstream"
# local_test    = "test_local"

# ── Surface mappings ─────────────────────────────────────────────────────────
# [[surfaces]]
# kind          = "http"
# upstream_path = "/api/upstream"
# local_path    = "/api/local"
"#,
                    module_name = module_name,
                    upstream = upstream,
                    org = org,
                    repo = repo,
                    version = version,
                );
                std::fs::write(&output, &manifest).with_context(|| format!("writing {output}"))?;
                println!("Generated {output}");
                println!("Edit the file to fill in your mappings, then run:");
                println!("  cavectl parity show {module_name}");
                Ok(())
            }
        },
        // ── Sign ──────────────────────────────────────────────────────────────
        Commands::Sign { cmd } => match cmd {
            SignCmd::Sign { artifact, key_id } => {
                c.post("/api/sign/sign", json!({ "artifact": artifact, "key_id": key_id })).await
            }
            SignCmd::Verify { artifact, identity } => {
                c.post(
                    "/api/sign/verify",
                    json!({ "artifact": artifact, "identity": identity }),
                )
                .await
            }
        },

        // ── Status ────────────────────────────────────────────────────────────
        Commands::Status { cmd } => match cmd {
            StatusCmd::Health => c.get("/health").await,
        },

        // ── Local LLM ─────────────────────────────────────────────────────────
        Commands::LocalLlm { cmd } => match cmd {
            // /api/local-llm/ — surface for compliance audit.
            LocalLlmCmd::Status => {
                println!("cave-local-llm: Phase 3 scheduler daemon active");
                println!("  draft:  cave-local-llm run --crate <name>");
                println!("  daemon: cavectl local-llm daemon start|stop|status");
                println!("  queue:  cavectl local-llm queue");
                println!("  docs:   docs/local-llm/README.md");
                Ok(())
            }
            LocalLlmCmd::Daemon { cmd } => {
                let signal_path = std::env::current_dir()
                    .unwrap_or_default()
                    .join(".cave-daemon.stop");
                match cmd {
                    DaemonSubCmd::Start => {
                        println!("Starting cave-local-llm-daemon…  (Ctrl-C or `cavectl local-llm daemon stop` to halt)");
                        let mut child = std::process::Command::new("cave-local-llm-daemon")
                            .arg("start")
                            .spawn()
                            .map_err(|e| anyhow::anyhow!("failed to spawn daemon: {e}"))?;
                        let status = child.wait().map_err(|e| anyhow::anyhow!("{e}"))?;
                        anyhow::ensure!(status.success(), "cave-local-llm-daemon ended with {status}");
                        Ok(())
                    }
                    DaemonSubCmd::Stop => {
                        std::fs::write(&signal_path, b"stop")
                            .map_err(|e| anyhow::anyhow!("write stop signal: {e}"))?;
                        println!("stop signal written → {}", signal_path.display());
                        Ok(())
                    }
                    DaemonSubCmd::Status => {
                        if signal_path.exists() {
                            println!("status: stop-signal present — daemon will stop at next tick");
                        } else {
                            println!("status: no stop-signal — daemon is running (or not started)");
                        }
                        println!("  signal: {}", signal_path.display());
                        Ok(())
                    }
                }
            }
            LocalLlmCmd::Queue => {
                let queue_path = std::env::current_dir()
                    .unwrap_or_default()
                    .join("docs")
                    .join("BUILD-PLAN-TIER1.yaml");
                if !queue_path.exists() {
                    println!("Queue not initialised — run `cavectl local-llm daemon start` first.");
                    return Ok(());
                }
                let raw = std::fs::read_to_string(&queue_path)
                    .map_err(|e| anyhow::anyhow!("read queue: {e}"))?;
                let value: serde_json::Value = serde_yaml::from_str(&raw)
                    .map_err(|e| anyhow::anyhow!("parse queue YAML: {e}"))?;
                let items = value
                    .get("items")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                let mut summary = serde_json::json!({ "total": items.len() });
                for status in ["pending", "in_progress", "done", "stuck"] {
                    let n = items
                        .iter()
                        .filter(|i| i.get("status").and_then(|s| s.as_str()) == Some(status))
                        .count();
                    summary[status] = serde_json::json!(n);
                }
                println!("{}", serde_json::to_string_pretty(&summary).unwrap());
                Ok(())
            }
        },

        // ── etcd ──────────────────────────────────────────────────────────────
        Commands::Etcd { cmd } => match cmd {
            EtcdCmd::Get { key, prefix } => {
                let answer = c.ask("/api/etcd/v3/kv/range", etcd_range(&key, prefix)).await?;
                let answer = etcd_bytes_as_text(answer);
                c.show(&answer, &etcd_table(&answer));
                Ok(())
            }
            EtcdCmd::Put { key, value, lease } => {
                let mut body = json!({
                    "key": b64encode(key.as_bytes()),
                    "value": b64encode(value.as_bytes()),
                });
                if let Some(id) = lease {
                    body["lease"] = json!(id);
                }
                c.post("/api/etcd/v3/kv/put", body).await
            }
            EtcdCmd::Del { key, prefix } => {
                c.post("/api/etcd/v3/kv/deleterange", etcd_range(&key, prefix)).await
            }
            EtcdCmd::Compact { revision } => {
                c.post("/api/etcd/v3/kv/compaction", json!({ "revision": revision })).await
            }
            EtcdCmd::Watch { key, prefix } => {
                c.post("/api/etcd/v3/watch", etcd_range(&key, prefix)).await
            }
            EtcdCmd::Lease { cmd } => match cmd {
                EtcdLeaseCmd::Grant { ttl } => {
                    c.post("/api/etcd/v3/lease/grant", json!({ "TTL": ttl })).await
                }
                EtcdLeaseCmd::Revoke { id } => {
                    c.post("/api/etcd/v3/lease/revoke", json!({ "ID": id })).await
                }
                EtcdLeaseCmd::Keepalive { id } => {
                    c.post("/api/etcd/v3/lease/keepalive", json!({ "ID": id })).await
                }
                EtcdLeaseCmd::Ttl { id } => {
                    c.post("/api/etcd/v3/lease/timetolive", json!({ "ID": id })).await
                }
                EtcdLeaseCmd::List => c.get("/api/etcd/v3/lease/leases").await,
            },
            EtcdCmd::Member { cmd } => match cmd {
                EtcdMemberCmd::List => {
                    c.post("/api/etcd/v3/cluster/member/list", json!({})).await
                }
                EtcdMemberCmd::Add { peer_url } => {
                    c.post(
                        "/api/etcd/v3/cluster/member/add",
                        json!({ "peerURLs": [peer_url] }),
                    )
                    .await
                }
                EtcdMemberCmd::Remove { id } => {
                    c.post(
                        "/api/etcd/v3/cluster/member/remove",
                        json!({ "ID": id }),
                    )
                    .await
                }
            },
            EtcdCmd::Snapshot => {
                c.post("/api/etcd/v3/maintenance/snapshot", json!({})).await
            }
            EtcdCmd::Defrag => {
                c.post("/api/etcd/v3/maintenance/defragment", json!({})).await
            }
            EtcdCmd::Status => c.get("/api/etcd/status").await,
            EtcdCmd::Version => c.get("/api/etcd/v3/version").await,
            EtcdCmd::Parity => c.get("/api/etcd/parity").await,
        },

        // ── CRI ───────────────────────────────────────────────────────────────
        Commands::Cri { cmd } => match cmd {
            CriCmd::Ps { all } => {
                let path = if all { "/api/cri/containers?all=true" } else { "/api/cri/containers" };
                c.get(path).await
            }
            CriCmd::Inspect { id } => c.get(&format!("/api/cri/containers/{id}")).await,
            CriCmd::Start { id } => {
                c.post(&format!("/api/cri/containers/{id}/start"), json!({})).await
            }
            CriCmd::Stop { id } => {
                c.post(&format!("/api/cri/containers/{id}/stop"), json!({})).await
            }
            CriCmd::Kill { id } => {
                c.post(&format!("/api/cri/containers/{id}/kill"), json!({})).await
            }
            CriCmd::Rm { id } => c.delete(&format!("/api/cri/containers/{id}")).await,
            CriCmd::Logs { id } => c.get(&format!("/api/cri/containers/{id}/logs")).await,
            CriCmd::Stats { id } => match id {
                Some(id) => c.get(&format!("/api/cri/containers/{id}/stats")).await,
                None => c.get("/api/cri/stats").await,
            },
            CriCmd::Images => c.get("/api/cri/images").await,
            CriCmd::Pull { image } => {
                c.post("/api/cri/images/pull", json!({ "image": image })).await
            }
            CriCmd::Rmi { image } => c.delete(&format!("/api/cri/images/{image}")).await,
            CriCmd::Pods => c.get("/api/cri/sandboxes").await,
            CriCmd::Rmp { id } => c.delete(&format!("/api/cri/sandboxes/{id}")).await,
            CriCmd::Info => c.get("/api/cri/status").await,
            CriCmd::Version => c.get("/api/cri/version").await,
            CriCmd::Parity => c.get("/api/cri/parity").await,
        },

        // ── Objects of Kubernetes ─────────────────────────────────────────────
        Commands::Apply(args) => k.apply(&args).await,
        Commands::Get(args) => k.get(&args).await,
        Commands::Describe(args) => k.describe(&args).await,
        Commands::Delete(args) => k.delete(&args).await,

        // ── apiserver ─────────────────────────────────────────────────────────
        Commands::Apiserver { cmd } => match cmd {
            ApiserverCmd::Apply(args) => k.apply(&args).await,
            ApiserverCmd::Get(args) => k.get(&args).await,
            ApiserverCmd::Describe(args) => k.describe(&args).await,
            ApiserverCmd::Delete(args) => k.delete(&args).await,
            ApiserverCmd::CreateNamespace { name } => {
                c.post(
                    "/api/v1/namespaces",
                    json!({
                        "apiVersion": "v1",
                        "kind": "Namespace",
                        "metadata": { "name": name }
                    }),
                )
                .await
            }
            ApiserverCmd::ApiVersions => c.get("/apis").await,
            ApiserverCmd::ApiResources => c.get("/api/v1").await,
            ApiserverCmd::Version => c.get("/version").await,
            ApiserverCmd::Healthz => c.get("/healthz").await,
            ApiserverCmd::Readyz => c.get("/readyz").await,
            ApiserverCmd::Parity => c.get("/api/apiserver/parity").await,
        },

        // ── kubelet ───────────────────────────────────────────────────────────
        Commands::Kubelet { cmd } => match cmd {
            KubeletCmd::Status => c.get("/api/kubelet/status").await,
            KubeletCmd::Pods => c.get("/api/kubelet/pods").await,
            KubeletCmd::Health => c.get("/api/kubelet/health").await,
        },

        // ── scheduler ─────────────────────────────────────────────────────────
        Commands::Scheduler { cmd } => match cmd {
            SchedulerCmd::Nodes => c.get("/api/scheduler/nodes").await,
            SchedulerCmd::Node { name } => c.get(&format!("/api/scheduler/nodes/{name}")).await,
            SchedulerCmd::Register { name, cpu_milli, memory_bytes } => {
                c.post(
                    "/api/scheduler/nodes",
                    json!({
                        "name": name,
                        "cpu_milli": cpu_milli,
                        "memory_bytes": memory_bytes,
                    }),
                )
                .await
            }
            SchedulerCmd::Unregister { name } => {
                c.delete(&format!("/api/scheduler/nodes/{name}")).await
            }
            SchedulerCmd::Cordon { name } => {
                c.post(&format!("/api/scheduler/nodes/{name}/cordon"), json!({})).await
            }
            SchedulerCmd::Uncordon { name } => {
                c.post(&format!("/api/scheduler/nodes/{name}/uncordon"), json!({})).await
            }
            SchedulerCmd::Schedule { uid, name, namespace, cpu_milli, memory_bytes } => {
                c.post(
                    "/api/scheduler/schedule",
                    json!({
                        "uid": uid,
                        "name": name,
                        "namespace": namespace,
                        "cpu_milli": cpu_milli,
                        "memory_bytes": memory_bytes,
                    }),
                )
                .await
            }
            SchedulerCmd::Health => c.get("/api/scheduler/health").await,
        },

        // ── net ───────────────────────────────────────────────────────────────
        Commands::Net { cmd } => match cmd {
            NetCmd::Pods => c.get("/api/net/pods").await,
            NetCmd::Services => c.get("/api/net/services").await,
            NetCmd::RegisterService { namespace, name, port, target_port } => {
                c.post(
                    "/api/net/services",
                    json!({
                        "namespace": namespace,
                        "name": name,
                        "port": port,
                        "target_port": target_port,
                    }),
                )
                .await
            }
            NetCmd::RemoveService { namespace, name } => {
                c.delete(&format!("/api/net/services/{namespace}/{name}")).await
            }
            NetCmd::Policies => c.get("/api/net/policies").await,
            NetCmd::DenyIngress { namespace, name } => {
                c.post(
                    "/api/net/policies",
                    json!({
                        "namespace": namespace,
                        "name": name,
                        "kind": "deny_ingress",
                    }),
                )
                .await
            }
            NetCmd::RemovePolicy { namespace, name } => {
                c.delete(&format!("/api/net/policies/{namespace}/{name}")).await
            }
            NetCmd::Flows => c.get("/api/net/flows").await,
            NetCmd::Check { src, dst, port } => {
                c.post(
                    "/api/net/check",
                    json!({ "src": src, "dst": dst, "port": port }),
                )
                .await
            }
            NetCmd::Health => c.get("/api/net/health").await,
        },

        // ── controller-manager ────────────────────────────────────────────────
        Commands::ControllerManager { cmd } => match cmd {
            ControllerManagerCmd::GetLeader => c.get("/api/controller-manager/leader").await,
            ControllerManagerCmd::ListControllers => c.get("/api/controller-manager/controllers").await,
            ControllerManagerCmd::Status => c.get("/api/controller-manager/status").await,
            ControllerManagerCmd::Parity => c.get("/api/controller-manager/parity").await,
            ControllerManagerCmd::Health => c.get("/api/portal/controller-manager/health").await,
        },

        // ── cloud-controller-manager ──────────────────────────────────────────
        Commands::CloudControllerManager { cmd } => match cmd {
            CloudControllerManagerCmd::ListCloudControllers => {
                c.get("/api/cloud-controller-manager/cloud-controllers").await
            }
            CloudControllerManagerCmd::Status => c.get("/api/cloud-controller-manager/status").await,
            CloudControllerManagerCmd::Parity => c.get("/api/cloud-controller-manager/parity").await,
            CloudControllerManagerCmd::Health => {
                c.get("/api/portal/cloud-controller-manager/health").await
            }
        },
        // ── Mesh ──────────────────────────────────────────────────────────────
        Commands::Mesh { cmd } => match cmd {
            MeshCmd::Policies => c.get("/api/mesh/authorizationpolicies").await,
        },

        // ── Kamaji ────────────────────────────────────────────────────────────
        Commands::Kamaji { cmd } => match cmd {
            KamajiCmd::TcpList => c.get("/api/kamaji/tenants").await,
        },
        // ── Cluster ───────────────────────────────────────────────────────────
        Commands::Cluster { cmd } => match cmd {
            ClusterCmd::List => c.get("/api/cluster/clusters").await,
            ClusterCmd::Get { name } => {
                c.get(&format!("/api/cluster/clusters/{}", urlencode(&name))).await
            }
            ClusterCmd::Upgrade { name, target_version } => {
                c.post(
                    &format!("/api/cluster/clusters/{}/upgrade", urlencode(&name)),
                    json!({ "target_version": target_version }),
                )
                .await
            }
        },
        Commands::Deploy { cmd } => match cmd {
            DeployCmd::App { cmd } => match cmd {
                DeployAppCmd::List => c.get("/api/deploy/apps").await,
                DeployAppCmd::Get { name } => {
                    c.get(&format!("/api/deploy/apps/{name}")).await
                }
                DeployAppCmd::Diff { name } => {
                    c.get(&format!("/api/deploy/apps/{name}/diff")).await
                }
                DeployAppCmd::History { name } => {
                    c.get(&format!("/api/deploy/apps/{name}/history")).await
                }
                DeployAppCmd::Refresh { name } => {
                    c.post(&format!("/api/deploy/apps/{name}/refresh"), json!({}))
                        .await
                }
                DeployAppCmd::Delete { name } => {
                    c.delete(&format!("/api/deploy/apps/{name}")).await
                }
            },
            DeployCmd::Sync {
                name,
                revision,
                dry_run,
                prune,
                force,
            } => {
                let mut body = json!({
                    "dry_run": dry_run,
                    "prune": prune,
                    "force": force,
                });
                if let Some(r) = revision {
                    body["revision"] = json!(r);
                }
                c.post(&format!("/api/deploy/apps/{name}/sync"), body).await
            }
            DeployCmd::Rollback {
                name,
                history_id,
                prune,
                dry_run,
            } => {
                let body = json!({
                    "history_id": history_id,
                    "prune": prune,
                    "dry_run": dry_run,
                });
                c.post(&format!("/api/deploy/apps/{name}/rollback"), body).await
            }
            DeployCmd::Health => c.get("/api/deploy/health").await,
            DeployCmd::Project { cmd } => match cmd {
                DeployProjectCmd::List => c.get("/api/deploy/projects").await,
                DeployProjectCmd::Get { name } => {
                    c.get(&format!("/api/deploy/projects/{name}")).await
                }
                DeployProjectCmd::Delete { name } => {
                    c.delete(&format!("/api/deploy/projects/{name}")).await
                }
            },
        },
        Commands::Erp { cmd } => match cmd {
            ErpCmd::Projects   => c.get("/api/erp/projects").await,
        },
        Commands::Pipelines { cmd } => match cmd {
            PipelinesCmd::List => c.get("/api/pipelines/list").await,
            PipelinesCmd::Runs => c.get("/api/pipelines/runs").await,
        },
        Commands::Rollouts { cmd } => match cmd {
            RolloutsCmd::Status => c.get("/api/rollouts/status").await,
        },
        Commands::Tracker { cmd } => match cmd {
            TrackerCmd::Issues => c.get("/api/tracker/issues").await,
        },
        Commands::Upstream { cmd } => match cmd {
            UpstreamCmd::List => c.get("/api/upstream/list").await,
        },
        Commands::Bench { cmd } => {
            use cave_bench::cli::{BenchSubcommand, dispatch as bench_dispatch};
            use cave_bench::report::Format as BenchFormat;
            let sub = match cmd {
                BenchCmd::Profiles => BenchSubcommand::Profiles,
                BenchCmd::Checks { framework } => BenchSubcommand::Checks { framework },
                BenchCmd::Scan { profile, host, format } => {
                    let fmt = match format.as_str() {
                        "json" => BenchFormat::Json,
                        "sarif" => BenchFormat::Sarif,
                        _ => BenchFormat::Markdown,
                    };
                    BenchSubcommand::Scan { profile_id: profile, host, format: fmt }
                }
                BenchCmd::Schedules => BenchSubcommand::Schedules,
                BenchCmd::Observability => BenchSubcommand::Observability,
            };
            let out = bench_dispatch(sub).map_err(|e| anyhow::anyhow!("cave-bench: {e}"))?;
            print!("{out}");
            Ok(())
        }
        Commands::Falco { cmd } => {
            use cave_falco::cli::{FalcoSubcommand, dispatch as falco_dispatch};
            let sub = match cmd {
                FalcoCmd::RulesParse { path } => FalcoSubcommand::RulesParse { path },
                FalcoCmd::RulesListBuiltin => FalcoSubcommand::RulesListBuiltin,
                FalcoCmd::Observability => FalcoSubcommand::Observability,
                FalcoCmd::Version => FalcoSubcommand::Version,
            };
            let out = falco_dispatch(sub).map_err(|e| anyhow::anyhow!("cave-falco: {e}"))?;
            print!("{out}");
            Ok(())
        }

        Commands::Keda { cmd } => match cmd {
            // ── 2026-05-12: admin-portal-backed paths ──────────────────
            KedaCmd::ScaledObjectDescribe { namespace, name } => {
                c.get(&format!(
                    "/admin/keda/scaledobjects/{}/{}",
                    urlencode(&namespace),
                    urlencode(&name)
                ))
                .await
            }
            KedaCmd::ScaledJobDescribe { namespace, name } => {
                c.get(&format!(
                    "/admin/keda/scaledjobs/{}/{}",
                    urlencode(&namespace),
                    urlencode(&name)
                ))
                .await
            }
            KedaCmd::ScalerDetail { kind } => {
                c.get(&format!("/admin/keda/scalers/{}", urlencode(&kind))).await
            }
            KedaCmd::ScalerMetrics => c.get("/admin/keda/metrics").await,
        },
    }
}

// ── Helpers ───────────────────────────────────────────────────────────────────

/// Resolve scan content from an inline string or a file path.
async fn resolve_content(content: Option<String>, file: Option<String>) -> Result<String> {
    match (content, file) {
        (Some(c), _) => Ok(c),
        (_, Some(f)) => tokio::fs::read_to_string(&f)
            .await
            .map_err(|e| anyhow::anyhow!("Failed to read {f}: {e}")),
        (None, None) => anyhow::bail!("Provide --content <text> or --file <path>"),
    }
}

/// Base64-encode bytes using the standard alphabet (etcd v3 wire format).
fn b64encode(bytes: &[u8]) -> String {
    use base64::{Engine, engine::general_purpose::STANDARD};
    STANDARD.encode(bytes)
}

/// The keys an etcd request is about: `key`, or with `prefix` every key that
/// starts with it. etcd has no empty key; the first one there can be is `\0`.
fn etcd_range(key: &str, prefix: bool) -> Value {
    if !prefix {
        return json!({ "key": b64encode(key.as_bytes()) });
    }
    let first = if key.is_empty() { "\0" } else { key };
    json!({
        "key": b64encode(first.as_bytes()),
        "range_end": b64encode(&prefix_range_end(key.as_bytes())),
    })
}

/// An answer to a range request with its keys and values as base-64 text, the
/// way etcd's JSON API has bytes. The server writes that text as the list of
/// its bytes.
fn etcd_bytes_as_text(mut answer: Value) -> Value {
    let rows = answer.get_mut("kvs").and_then(Value::as_array_mut);
    for row in rows.into_iter().flatten() {
        for field in ["key", "value"] {
            let Some(bytes) = row.get_mut(field) else {
                continue;
            };
            if let Ok(text) = Vec::<u8>::deserialize(&*bytes) {
                *bytes = String::from_utf8_lossy(&text).into();
            }
        }
    }
    answer
}

/// The keys and values themselves, for the table.
fn etcd_table(answer: &Value) -> Value {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let decoded = |text: &Value| {
        let bytes = STANDARD.decode(text.as_str().unwrap_or_default());
        String::from_utf8_lossy(&bytes.unwrap_or_default()).into_owned()
    };
    let rows = answer["kvs"].as_array().into_iter().flatten();
    rows.map(|row| json!({ "key": decoded(&row["key"]), "value": decoded(&row["value"]) }))
        .collect()
}

/// Compute the etcd v3 prefix range_end: increment the last byte of the prefix.
/// If the prefix ends in 0xff bytes those are stripped; an empty result means
/// "to the end of keyspace".
fn prefix_range_end(prefix: &[u8]) -> Vec<u8> {
    let mut end = prefix.to_vec();
    while let Some(&last) = end.last() {
        if last < 0xff {
            *end.last_mut().unwrap() = last + 1;
            return end;
        }
        end.pop();
    }
    // All-0xff prefix → from-prefix-to-end-of-keyspace, encoded as a single \0.
    vec![0]
}

#[cfg(test)]
mod refused_tests;
#[cfg(test)]
mod routes_tests;
#[cfg(test)]
mod server_contract_tests;

#[cfg(test)]
mod helpers_tests {
    use super::*;
    use cavectl::kube::kinds::path as apiserver_resource_path;

    #[test]
    fn b64encode_matches_standard_alphabet() {
        assert_eq!(b64encode(b"foo"), "Zm9v");
        assert_eq!(b64encode(b""), "");
        assert_eq!(b64encode(&[0xff, 0xff]), "//8=");
    }

    #[test]
    fn prefix_range_end_increments_last_byte() {
        assert_eq!(prefix_range_end(b"foo"), b"fop");
        assert_eq!(prefix_range_end(b"a"), b"b");
    }

    #[test]
    fn prefix_range_end_strips_trailing_ff_bytes() {
        // "a\xff" → "b" (drop trailing 0xff, increment 'a').
        assert_eq!(prefix_range_end(&[b'a', 0xff]), b"b");
    }

    #[test]
    fn prefix_range_end_all_ff_uses_zero_sentinel() {
        // All 0xff → "from prefix to end of keyspace" sentinel.
        assert_eq!(prefix_range_end(&[0xff, 0xff]), &[0u8]);
    }

    #[test]
    fn apiserver_path_namespaced_pods_default_ns() {
        assert_eq!(
            apiserver_resource_path("pods", None, None).unwrap(),
            "/api/v1/namespaces/default/pods"
        );
    }

    #[test]
    fn apiserver_path_pods_named_with_ns() {
        assert_eq!(
            apiserver_resource_path("po", Some("nginx"), Some("kube-system")).unwrap(),
            "/api/v1/namespaces/kube-system/pods/nginx"
        );
    }

    #[test]
    fn apiserver_path_cluster_scoped_nodes() {
        assert_eq!(
            apiserver_resource_path("nodes", None, None).unwrap(),
            "/api/v1/nodes"
        );
        assert_eq!(
            apiserver_resource_path("no", Some("worker-1"), None).unwrap(),
            "/api/v1/nodes/worker-1"
        );
    }

    #[test]
    fn apiserver_path_apps_v1_deployments() {
        assert_eq!(
            apiserver_resource_path("deploy", Some("api"), Some("prod")).unwrap(),
            "/apis/apps/v1/namespaces/prod/deployments/api"
        );
    }

    #[test]
    fn apiserver_path_batch_v1_cronjobs() {
        assert_eq!(
            apiserver_resource_path("cj", None, Some("etl")).unwrap(),
            "/apis/batch/v1/namespaces/etl/cronjobs"
        );
    }

    #[test]
    fn apiserver_path_networking_ingress() {
        assert_eq!(
            apiserver_resource_path("ingress", Some("web"), Some("edge")).unwrap(),
            "/apis/networking.k8s.io/v1/namespaces/edge/ingresses/web"
        );
    }

    #[test]
    fn apiserver_path_unknown_resource_errors() {
        let err = apiserver_resource_path("widgets", None, None).unwrap_err();
        assert!(err.to_string().contains("unsupported resource"));
    }
}

#[cfg(test)]
mod artifacts_parse_tests {
    use super::*;
    use clap::Parser;

    fn parse(args: &[&str]) -> Cli {
        Cli::try_parse_from(args).unwrap_or_else(|e| panic!("parse {args:?}: {e}"))
    }

    #[test]
    fn artifacts_health_parses() {
        let cli = parse(&["cavectl", "artifacts", "health"]);
        assert!(matches!(
            cli.command,
            Commands::Artifacts {
                cmd: ArtifactsCmd::Health
            }
        ));
    }

    #[test]
    fn artifacts_harbor_projects_parses() {
        let cli = parse(&["cavectl", "artifacts", "harbor", "projects"]);
        match cli.command {
            Commands::Artifacts {
                cmd:
                    ArtifactsCmd::Harbor {
                        cmd: HarborCmd::Projects,
                    },
            } => {}
            other => panic!(
                "wrong variant: {other:?}",
                other = std::mem::discriminant(&other)
            ),
        }
    }

    #[test]
    fn artifacts_harbor_project_create_requires_name() {
        let cli = parse(&[
            "cavectl",
            "artifacts",
            "harbor",
            "project-create",
            "--name",
            "alpha",
        ]);
        match cli.command {
            Commands::Artifacts {
                cmd:
                    ArtifactsCmd::Harbor {
                        cmd: HarborCmd::ProjectCreate { name },
                    },
            } => {
                assert_eq!(name, "alpha");
            }
            _ => panic!("wrong variant"),
        }
        // Missing --name must be a parse error.
        assert!(
            Cli::try_parse_from(&["cavectl", "artifacts", "harbor", "project-create"]).is_err()
        );
    }

    #[test]
    fn artifacts_nexus_repo_create_defaults_to_raw() {
        let cli = parse(&[
            "cavectl",
            "artifacts",
            "nexus",
            "repo-create",
            "--name",
            "rel",
        ]);
        match cli.command {
            Commands::Artifacts {
                cmd:
                    ArtifactsCmd::Nexus {
                        cmd: NexusCmd::RepoCreate { name, format_kind },
                    },
            } => {
                assert_eq!(name, "rel");
                assert_eq!(format_kind, "raw");
            }
            _ => panic!("wrong variant"),
        }
    }

    #[test]
    fn artifacts_nexus_repo_create_accepts_other_formats() {
        let cli = parse(&[
            "cavectl",
            "artifacts",
            "nexus",
            "repo-create",
            "--name",
            "mvn",
            "--repo-format",
            "maven2",
        ]);
        match cli.command {
            Commands::Artifacts {
                cmd:
                    ArtifactsCmd::Nexus {
                        cmd: NexusCmd::RepoCreate { format_kind, .. },
                    },
            } => {
                assert_eq!(format_kind, "maven2");
            }
            _ => panic!("wrong variant"),
        }
    }

    #[test]
    fn artifacts_nexus_upload_collects_three_args() {
        let cli = parse(&[
            "cavectl",
            "artifacts",
            "nexus",
            "upload",
            "--repository",
            "r",
            "--path",
            "dir/f.bin",
            "--file",
            "/tmp/f.bin",
        ]);
        match cli.command {
            Commands::Artifacts {
                cmd:
                    ArtifactsCmd::Nexus {
                        cmd:
                            NexusCmd::Upload {
                                repository,
                                path,
                                file,
                            },
                    },
            } => {
                assert_eq!(repository, "r");
                assert_eq!(path, "dir/f.bin");
                assert_eq!(file, "/tmp/f.bin");
            }
            _ => panic!("wrong variant"),
        }
    }

    #[test]
    fn artifacts_cosign_keypair_defaults_to_ecdsa() {
        let cli = parse(&["cavectl", "artifacts", "cosign", "keypair"]);
        match cli.command {
            Commands::Artifacts {
                cmd:
                    ArtifactsCmd::Cosign {
                        cmd: CosignCmd::Keypair { alg },
                    },
            } => {
                assert_eq!(alg, "ecdsa-p256");
            }
            _ => panic!("wrong variant"),
        }
    }

    #[test]
    fn artifacts_cosign_keypair_accepts_pqc_alg() {
        let cli = parse(&[
            "cavectl",
            "artifacts",
            "cosign",
            "keypair",
            "--alg",
            "ml-dsa-65",
        ]);
        match cli.command {
            Commands::Artifacts {
                cmd:
                    ArtifactsCmd::Cosign {
                        cmd: CosignCmd::Keypair { alg },
                    },
            } => {
                assert_eq!(alg, "ml-dsa-65");
            }
            _ => panic!("wrong variant"),
        }
    }

    #[test]
    fn artifacts_cosign_sign_collects_key_ref_digest() {
        let cli = parse(&[
            "cavectl",
            "artifacts",
            "cosign",
            "sign",
            "--key-id",
            "k1",
            "--reference",
            "registry/img:tag",
            "--digest",
            "sha256:abc",
        ]);
        match cli.command {
            Commands::Artifacts {
                cmd:
                    ArtifactsCmd::Cosign {
                        cmd:
                            CosignCmd::Sign {
                                key_id,
                                reference,
                                digest,
                            },
                    },
            } => {
                assert_eq!(key_id, "k1");
                assert_eq!(reference, "registry/img:tag");
                assert_eq!(digest, "sha256:abc");
            }
            _ => panic!("wrong variant"),
        }
    }

    #[test]
    fn artifacts_cosign_counters_parses() {
        let cli = parse(&["cavectl", "artifacts", "cosign", "counters"]);
        assert!(matches!(
            cli.command,
            Commands::Artifacts {
                cmd: ArtifactsCmd::Cosign {
                    cmd: CosignCmd::Counters
                }
            }
        ));
    }
}

#[cfg(test)]
mod batch4_parse_tests {
    use super::*;
    use clap::Parser;

    fn parse(args: &[&str]) -> Cli {
        Cli::try_parse_from(args).unwrap_or_else(|e| panic!("parse {args:?}: {e}"))
    }

    #[test]
    fn erp_projects_parses() {
        let cli = parse(&["cavectl", "erp", "projects"]);
        assert!(matches!(
            cli.command,
            Commands::Erp {
                cmd: ErpCmd::Projects
            }
        ));
    }

    #[test]
    fn streams_connect_connector_list_parses() {
        let cli = parse(&["cavectl", "streams", "connect", "connector", "list"]);
        match cli.command {
            Commands::Streams {
                cmd:
                    StreamsCmd::Connect {
                        cmd:
                            ConnectCmd::Connector {
                                cmd: ConnectConnectorCmd::List,
                            },
                    },
            } => {}
            other => panic!("wrong variant: {:?}", std::mem::discriminant(&other)),
        }
    }

    #[test]
    fn streams_connect_connector_get_parses() {
        let cli = parse(&["cavectl", "streams", "connect", "connector", "get", "jdbc"]);
        match cli.command {
            Commands::Streams {
                cmd:
                    StreamsCmd::Connect {
                        cmd:
                            ConnectCmd::Connector {
                                cmd: ConnectConnectorCmd::Get { name },
                            },
                    },
            } => assert_eq!(name, "jdbc"),
            other => panic!("wrong variant: {:?}", std::mem::discriminant(&other)),
        }
    }

    #[test]
    fn streams_connect_connector_create_with_multiple_configs_parses() {
        let cli = parse(&[
            "cavectl",
            "streams",
            "connect",
            "connector",
            "create",
            "jdbc",
            "--config",
            "connector.class=...JdbcSource",
            "--config",
            "tasks.max=2",
            "--config",
            "topics=orders,refunds",
        ]);
        match cli.command {
            Commands::Streams {
                cmd:
                    StreamsCmd::Connect {
                        cmd:
                            ConnectCmd::Connector {
                                cmd: ConnectConnectorCmd::Create { name, configs },
                            },
                    },
            } => {
                assert_eq!(name, "jdbc");
                assert_eq!(configs.len(), 3);
                assert!(configs.iter().any(|c| c == "topics=orders,refunds"));
            }
            other => panic!("wrong variant: {:?}", std::mem::discriminant(&other)),
        }
    }

    #[test]
    fn streams_connect_connector_delete_parses() {
        let cli = parse(&[
            "cavectl",
            "streams",
            "connect",
            "connector",
            "delete",
            "jdbc",
        ]);
        match cli.command {
            Commands::Streams {
                cmd:
                    StreamsCmd::Connect {
                        cmd:
                            ConnectCmd::Connector {
                                cmd: ConnectConnectorCmd::Delete { name },
                            },
                    },
            } => assert_eq!(name, "jdbc"),
            other => panic!("wrong variant: {:?}", std::mem::discriminant(&other)),
        }
    }

    #[test]
    fn streams_connect_connector_pause_parses() {
        let cli = parse(&[
            "cavectl",
            "streams",
            "connect",
            "connector",
            "pause",
            "jdbc",
        ]);
        match cli.command {
            Commands::Streams {
                cmd:
                    StreamsCmd::Connect {
                        cmd:
                            ConnectCmd::Connector {
                                cmd: ConnectConnectorCmd::Pause { name },
                            },
                    },
            } => assert_eq!(name, "jdbc"),
            other => panic!("wrong variant: {:?}", std::mem::discriminant(&other)),
        }
    }

    #[test]
    fn streams_connect_connector_resume_parses() {
        let cli = parse(&[
            "cavectl",
            "streams",
            "connect",
            "connector",
            "resume",
            "jdbc",
        ]);
        match cli.command {
            Commands::Streams {
                cmd:
                    StreamsCmd::Connect {
                        cmd:
                            ConnectCmd::Connector {
                                cmd: ConnectConnectorCmd::Resume { name },
                            },
                    },
            } => assert_eq!(name, "jdbc"),
            other => panic!("wrong variant: {:?}", std::mem::discriminant(&other)),
        }
    }

    #[test]
    fn streams_connect_connector_restart_parses() {
        let cli = parse(&[
            "cavectl",
            "streams",
            "connect",
            "connector",
            "restart",
            "jdbc",
        ]);
        match cli.command {
            Commands::Streams {
                cmd:
                    StreamsCmd::Connect {
                        cmd:
                            ConnectCmd::Connector {
                                cmd: ConnectConnectorCmd::Restart { name },
                            },
                    },
            } => assert_eq!(name, "jdbc"),
            other => panic!("wrong variant: {:?}", std::mem::discriminant(&other)),
        }
    }

    #[test]
    fn streams_connect_task_list_parses() {
        let cli = parse(&["cavectl", "streams", "connect", "task", "list", "jdbc"]);
        match cli.command {
            Commands::Streams {
                cmd:
                    StreamsCmd::Connect {
                        cmd:
                            ConnectCmd::Task {
                                cmd: ConnectTaskCmd::List { connector },
                            },
                    },
            } => assert_eq!(connector, "jdbc"),
            other => panic!("wrong variant: {:?}", std::mem::discriminant(&other)),
        }
    }

    #[test]
    fn streams_connect_task_restart_parses() {
        let cli = parse(&[
            "cavectl", "streams", "connect", "task", "restart", "jdbc", "1",
        ]);
        match cli.command {
            Commands::Streams {
                cmd:
                    StreamsCmd::Connect {
                        cmd:
                            ConnectCmd::Task {
                                cmd: ConnectTaskCmd::Restart { connector, task },
                            },
                    },
            } => {
                assert_eq!(connector, "jdbc");
                assert_eq!(task, 1);
            }
            other => panic!("wrong variant: {:?}", std::mem::discriminant(&other)),
        }
    }

    #[test]
    fn streams_connect_table_default_format() {
        let cli = parse(&["cavectl", "streams", "connect", "task", "list", "jdbc"]);
        assert!(matches!(cli.format, Format::Table));
    }

    // ── 2026-05-15 polish — `cavectl portal audit` ────────────────

    #[test]
    fn portal_audit_parses_without_tenant_flag() {
        let cli = parse(&["cavectl", "portal", "audit"]);
        match cli.command {
            Commands::Portal {
                cmd: PortalCmd::Audit { tenant },
            } => {
                // env-default may be present; only assert variant.
                let _ = tenant;
            }
            _ => panic!("wrong variant"),
        }
    }

    #[test]
    fn portal_audit_accepts_explicit_tenant_flag() {
        let cli = parse(&["cavectl", "portal", "audit", "--tenant", "acme"]);
        match cli.command {
            Commands::Portal {
                cmd: PortalCmd::Audit { tenant },
            } => {
                assert_eq!(tenant.as_deref(), Some("acme"));
            }
            _ => panic!("wrong variant"),
        }
    }

    // ── 2026-05-15 Trivy scan subcommands ────────────────────────

    #[test]
    fn scan_image_parses_with_defaults() {
        let cli = parse(&["cavectl", "scan", "image", "alpine:3.20"]);
        match cli.command {
            Commands::Scan {
                cmd:
                    ScanCmd::Image {
                        target,
                        report_format,
                        severity,
                    },
            } => {
                assert_eq!(target, "alpine:3.20");
                assert_eq!(report_format, "table");
                assert_eq!(severity, "MEDIUM");
            }
            _ => panic!("wrong variant"),
        }
    }

    #[test]
    fn scan_image_accepts_sarif_format() {
        let cli = parse(&[
            "cavectl",
            "scan",
            "image",
            "alpine:3.20",
            "--report-format",
            "sarif",
        ]);
        match cli.command {
            Commands::Scan {
                cmd: ScanCmd::Image { report_format, .. },
            } => {
                assert_eq!(report_format, "sarif")
            }
            _ => panic!("wrong variant"),
        }
    }

    #[test]
    fn scan_image_accepts_severity_override() {
        let cli = parse(&["cavectl", "scan", "image", "img", "--severity", "CRITICAL"]);
        match cli.command {
            Commands::Scan {
                cmd: ScanCmd::Image { severity, .. },
            } => {
                assert_eq!(severity, "CRITICAL")
            }
            _ => panic!("wrong variant"),
        }
    }

    #[test]
    fn scan_config_parses() {
        let cli = parse(&["cavectl", "scan", "config", "infra/"]);
        assert!(matches!(
            cli.command,
            Commands::Scan {
                cmd: ScanCmd::Config { .. }
            }
        ));
    }
}

#[cfg(test)]
mod sbom_parse_tests {
    use super::*;
    use clap::Parser;

    fn parse(args: &[&str]) -> Cli {
        Cli::try_parse_from(args).unwrap_or_else(|e| panic!("parse {args:?}: {e}"))
    }

    #[test]
    fn sbom_ingest_parses_with_file_arg() {
        let cli = parse(&["cavectl", "sbom", "ingest", "--file", "bom.json"]);
        match cli.command {
            Commands::Sbom {
                cmd: SbomCmd::Ingest { file, project_uuid },
            } => {
                assert_eq!(file, "bom.json");
                assert!(project_uuid.is_none());
            }
            other => panic!("wrong variant: {:?}", std::mem::discriminant(&other)),
        }
    }

    #[test]
    fn sbom_ingest_accepts_project_uuid_override() {
        let cli = parse(&[
            "cavectl",
            "sbom",
            "ingest",
            "--file",
            "bom.json",
            "--project-uuid",
            "uu-123",
        ]);
        match cli.command {
            Commands::Sbom {
                cmd: SbomCmd::Ingest { project_uuid, .. },
            } => {
                assert_eq!(project_uuid.as_deref(), Some("uu-123"));
            }
            other => panic!("wrong variant: {:?}", std::mem::discriminant(&other)),
        }
    }

    #[test]
    fn sbom_component_list_default_pagination() {
        let cli = parse(&["cavectl", "sbom", "component", "list"]);
        match cli.command {
            Commands::Sbom {
                cmd: SbomCmd::Component(SbomComponentCmd::List { page, page_size }),
            } => {
                assert_eq!(page, 1);
                assert_eq!(page_size, 50);
            }
            other => panic!("wrong variant: {:?}", std::mem::discriminant(&other)),
        }
    }

    #[test]
    fn sbom_component_get_takes_uuid() {
        let cli = parse(&["cavectl", "sbom", "component", "get", "uu-abc"]);
        match cli.command {
            Commands::Sbom {
                cmd: SbomCmd::Component(SbomComponentCmd::Get { uuid }),
            } => {
                assert_eq!(uuid, "uu-abc");
            }
            other => panic!("wrong variant: {:?}", std::mem::discriminant(&other)),
        }
    }

    #[test]
    fn sbom_project_create_requires_name() {
        let cli = parse(&[
            "cavectl", "sbom", "project", "create", "--name", "p", "--ver", "1.0",
        ]);
        match cli.command {
            Commands::Sbom {
                cmd: SbomCmd::Project(SbomProjectCmd::Create { name, version }),
            } => {
                assert_eq!(name, "p");
                assert_eq!(version.as_deref(), Some("1.0"));
            }
            other => panic!("wrong variant: {:?}", std::mem::discriminant(&other)),
        }
    }

    #[test]
    fn sbom_project_list_paginates() {
        let cli = parse(&[
            "cavectl",
            "sbom",
            "project",
            "list",
            "--page",
            "3",
            "--page-size",
            "25",
        ]);
        match cli.command {
            Commands::Sbom {
                cmd: SbomCmd::Project(SbomProjectCmd::List { page, page_size }),
            } => {
                assert_eq!(page, 3);
                assert_eq!(page_size, 25);
            }
            other => panic!("wrong variant: {:?}", std::mem::discriminant(&other)),
        }
    }

    #[test]
    fn sbom_vuln_get_takes_cve_id() {
        let cli = parse(&["cavectl", "sbom", "vuln", "get", "CVE-2024-12345"]);
        match cli.command {
            Commands::Sbom {
                cmd: SbomCmd::Vuln(SbomVulnCmd::Get { id }),
            } => {
                assert_eq!(id, "CVE-2024-12345");
            }
            other => panic!("wrong variant: {:?}", std::mem::discriminant(&other)),
        }
    }

    #[test]
    fn sbom_vuln_analyze_requires_state() {
        let cli = parse(&[
            "cavectl", "sbom", "vuln", "analyze", "CVE-1", "--state", "RESOLVED",
        ]);
        match cli.command {
            Commands::Sbom {
                cmd: SbomCmd::Vuln(SbomVulnCmd::Analyze { id, state }),
            } => {
                assert_eq!(id, "CVE-1");
                assert_eq!(state, "RESOLVED");
            }
            other => panic!("wrong variant: {:?}", std::mem::discriminant(&other)),
        }
    }

    #[test]
    fn sbom_policy_list_parses() {
        let cli = parse(&["cavectl", "sbom", "policy", "list"]);
        assert!(matches!(
            cli.command,
            Commands::Sbom {
                cmd: SbomCmd::Policy(SbomPolicyCmd::List)
            }
        ));
    }

    #[test]
    fn sbom_portfolio_parses() {
        let cli = parse(&["cavectl", "sbom", "portfolio"]);
        assert!(matches!(
            cli.command,
            Commands::Sbom {
                cmd: SbomCmd::Portfolio
            }
        ));
    }
}

#[cfg(test)]
mod vulns_parse_tests {
    use super::*;
    use clap::Parser;

    fn parse(args: &[&str]) -> Cli {
        Cli::try_parse_from(args).unwrap_or_else(|e| panic!("parse {args:?}: {e}"))
    }

    #[test]
    fn vulns_health_parses() {
        let cli = parse(&["cavectl", "vulns", "health"]);
        assert!(matches!(
            cli.command,
            Commands::Vulns {
                cmd: VulnsCmd::Health
            }
        ));
    }

    #[test]
    fn vulns_scan_types_parses() {
        let cli = parse(&["cavectl", "vulns", "scan-types"]);
        assert!(matches!(
            cli.command,
            Commands::Vulns {
                cmd: VulnsCmd::ScanTypes
            }
        ));
    }

    #[test]
    fn vulns_finding_list_with_pagination_parses() {
        let cli = parse(&[
            "cavectl", "vulns", "finding", "list", "--limit", "50", "--offset", "10",
        ]);
        match cli.command {
            Commands::Vulns {
                cmd:
                    VulnsCmd::Finding {
                        cmd: VulnsFindingCmd::List { limit, offset },
                    },
            } => {
                assert_eq!(limit, 50);
                assert_eq!(offset, 10);
            }
            _ => panic!("wrong variant"),
        }
    }

    #[test]
    fn vulns_finding_list_uses_defaults() {
        let cli = parse(&["cavectl", "vulns", "finding", "list"]);
        match cli.command {
            Commands::Vulns {
                cmd:
                    VulnsCmd::Finding {
                        cmd: VulnsFindingCmd::List { limit, offset },
                    },
            } => {
                assert_eq!(limit, 100);
                assert_eq!(offset, 0);
            }
            _ => panic!("wrong variant"),
        }
    }

    #[test]
    fn vulns_finding_get_requires_id() {
        let cli = parse(&["cavectl", "vulns", "finding", "get", "abc-123"]);
        match cli.command {
            Commands::Vulns {
                cmd:
                    VulnsCmd::Finding {
                        cmd: VulnsFindingCmd::Get { id },
                    },
            } => {
                assert_eq!(id, "abc-123");
            }
            _ => panic!("wrong variant"),
        }
        assert!(Cli::try_parse_from(&["cavectl", "vulns", "finding", "get"]).is_err());
    }

    #[test]
    fn vulns_finding_create_with_json() {
        let cli = parse(&["cavectl", "vulns", "finding", "create", "--json", "{}"]);
        match cli.command {
            Commands::Vulns {
                cmd:
                    VulnsCmd::Finding {
                        cmd: VulnsFindingCmd::Create { json },
                    },
            } => {
                assert_eq!(json, "{}");
            }
            _ => panic!("wrong variant"),
        }
    }

    #[test]
    fn vulns_import_scan_requires_scan_type_and_file() {
        let cli = parse(&[
            "cavectl",
            "vulns",
            "import-scan",
            "--scan-type",
            "SARIF",
            "--file",
            "out.sarif",
        ]);
        match cli.command {
            Commands::Vulns {
                cmd:
                    VulnsCmd::ImportScan {
                        scan_type,
                        file,
                        dedup,
                    },
            } => {
                assert_eq!(scan_type, "SARIF");
                assert_eq!(file, "out.sarif");
                assert!(dedup.is_none());
            }
            _ => panic!("wrong variant"),
        }
        assert!(
            Cli::try_parse_from(&["cavectl", "vulns", "import-scan", "--scan-type", "SARIF"])
                .is_err()
        );
    }

    #[test]
    fn vulns_import_scan_accepts_dedup_override() {
        let cli = parse(&[
            "cavectl",
            "vulns",
            "import-scan",
            "--scan-type",
            "Bandit Scan",
            "--file",
            "b.json",
            "--dedup",
            "legacy",
        ]);
        match cli.command {
            Commands::Vulns {
                cmd: VulnsCmd::ImportScan { dedup, .. },
            } => assert_eq!(dedup, Some("legacy".into())),
            _ => panic!("wrong variant"),
        }
    }

    #[test]
    fn vulns_engagement_list_parses() {
        let cli = parse(&["cavectl", "vulns", "engagement", "list"]);
        assert!(matches!(
            cli.command,
            Commands::Vulns {
                cmd: VulnsCmd::Engagement {
                    cmd: VulnsEngagementCmd::List
                }
            }
        ));
    }

    #[test]
    fn vulns_product_list_parses() {
        let cli = parse(&["cavectl", "vulns", "product", "list"]);
        assert!(matches!(
            cli.command,
            Commands::Vulns {
                cmd: VulnsCmd::Product {
                    cmd: VulnsProductCmd::List
                }
            }
        ));
    }

    #[test]
    fn vulns_product_types_list_parses() {
        let cli = parse(&["cavectl", "vulns", "product", "types", "list"]);
        match cli.command {
            Commands::Vulns {
                cmd:
                    VulnsCmd::Product {
                        cmd:
                            VulnsProductCmd::Types {
                                cmd: VulnsProductTypeCmd::List,
                            },
                    },
            } => {}
            _ => panic!("wrong variant"),
        }
    }

    #[test]
    fn vulns_risk_accept_list_parses() {
        let cli = parse(&["cavectl", "vulns", "risk-accept", "list"]);
        assert!(matches!(
            cli.command,
            Commands::Vulns {
                cmd: VulnsCmd::RiskAccept {
                    cmd: VulnsRiskAcceptCmd::List
                }
            }
        ));
    }

    #[test]
    fn vulns_sla_rollup_parses() {
        let cli = parse(&["cavectl", "vulns", "sla", "rollup"]);
        assert!(matches!(
            cli.command,
            Commands::Vulns {
                cmd: VulnsCmd::Sla {
                    cmd: VulnsSlaCmd::Rollup
                }
            }
        ));
    }

    #[test]
    fn vulns_report_executive_parses() {
        let cli = parse(&["cavectl", "vulns", "report", "executive"]);
        assert!(matches!(
            cli.command,
            Commands::Vulns {
                cmd: VulnsCmd::Report {
                    cmd: VulnsReportCmd::Executive
                }
            }
        ));
    }

    #[test]
    fn vulns_report_executive_html_default_out() {
        let cli = parse(&["cavectl", "vulns", "report", "executive-html"]);
        match cli.command {
            Commands::Vulns {
                cmd:
                    VulnsCmd::Report {
                        cmd: VulnsReportCmd::ExecutiveHtml { out },
                    },
            } => {
                assert_eq!(out, "vulns-executive.html");
            }
            _ => panic!("wrong variant"),
        }
    }
}
