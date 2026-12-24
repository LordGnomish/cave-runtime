// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The modules whose routes this server has, for the first page and for programs.
//!
//! "Served" means that the server has the routes of the module, and no more: a
//! route whose feature is not there yet says so itself.

use cave_upstream::TRACKED_PROJECTS;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// The crates of the router in `main.rs`, and where each says that it answers.
/// A test compares both with the router.
pub const MODULES: &[(&str, Option<&str>)] = &[
    ("cave-admission", Some("/api/v1/admission/health")),
    ("cave-ai-obs", Some("/api/ai-obs/health")),
    ("cave-alerts", Some("/api/alerts/health")),
    ("cave-apiserver", Some("/api/apiserver/health")),
    ("cave-artifacts", Some("/api/artifacts/health")),
    ("cave-auth", None),
    ("cave-backup", Some("/api/backup/health")),
    ("cave-certs", Some("/api/certs/health")),
    ("cave-changelog", Some("/api/changelog/health")),
    ("cave-chaos", Some("/api/chaos/health")),
    ("cave-chat", Some("/api/chat/health")),
    ("cave-cluster", Some("/api/cluster/health")),
    ("cave-compliance", Some("/api/compliance/health")),
    ("cave-container-scan", Some("/api/container-scan/health")),
    ("cave-cost", Some("/api/cost/health")),
    ("cave-cost-alloc", Some("/api/v1/finops/health")),
    ("cave-cri", Some("/api/cri/health")),
    ("cave-crm", Some("/api/crm/health")),
    ("cave-dashboard", Some("/api/dashboard/health")),
    ("cave-dast", Some("/api/dast/health")),
    ("cave-deploy", Some("/api/deploy/health")),
    ("cave-devlake", Some("/api/devlake/health")),
    ("cave-dns", None),
    ("cave-docdb", Some("/api/docdb/health")),
    ("cave-docs", Some("/api/docs/health")),
    ("cave-docs-site", Some("/api/v1/docs-site/health")),
    ("cave-erp", Some("/api/erp/health")),
    ("cave-etcd", Some("/api/etcd/health")),
    ("cave-flags", Some("/api/flags/health")),
    ("cave-forensics", Some("/api/forensics/health")),
    ("cave-gateway", Some("/api/gateway/health")),
    ("cave-gitops-config", Some("/api/gitops/health")),
    ("cave-incidents", Some("/api/incidents/health")),
    ("cave-infra", Some("/api/infra/health")),
    ("cave-kamaji", None),
    ("cave-kubelet", Some("/api/kubelet/health")),
    ("cave-lint", Some("/api/lint/health")),
    ("cave-llm-gateway", Some("/v1/health")),
    ("cave-logs", None),
    ("cave-mesh", Some("/api/mesh/health")),
    ("cave-metrics", None),
    ("cave-net", Some("/api/net/health")),
    ("cave-oncall", Some("/api/oncall/health")),
    ("cave-pam", Some("/api/pam/health")),
    ("cave-pii", Some("/api/pii/health")),
    ("cave-pipelines", Some("/api/pipelines/health")),
    ("cave-policy", Some("/api/policy/health")),
    ("cave-portal", Some("/api/portal/health")),
    ("cave-profiler", Some("/api/profiler/health")),
    ("cave-rdbms", Some("/api/rdbms/health")),
    ("cave-rdbms-operator", Some("/api/pg/health")),
    ("cave-rollouts", Some("/api/rollouts/health")),
    ("cave-runbook", Some("/api/runbook/health")),
    ("cave-sbom", Some("/api/sbom/health")),
    ("cave-scaffold", Some("/api/scaffold/health")),
    ("cave-scan", Some("/api/scan/health")),
    ("cave-scheduler", Some("/api/scheduler/health")),
    ("cave-secrets", Some("/api/secrets/health")),
    ("cave-security", Some("/api/security/health")),
    ("cave-sign", Some("/api/sign/health")),
    ("cave-slo", Some("/api/slo/health")),
    ("cave-status", Some("/api/status/health")),
    ("cave-store", None),
    ("cave-streams", Some("/api/streams/health")),
    ("cave-trace", None),
    ("cave-tracker", Some("/api/tracker/health")),
    ("cave-uptime", Some("/api/uptime/health")),
    ("cave-vault", Some("/v1/sys/health")),
    ("cave-vulns", Some("/api/vulns/health")),
    ("cave-workflows", Some("/api/workflows/health")),
];

fn id(name: &str) -> &str {
    name.strip_prefix("cave-").unwrap_or(name)
}

/// Every module of the server, and those that are only followed: what it is
/// called, which projects it follows, and whether the server has its routes.
pub fn list() -> Value {
    let served: BTreeMap<_, _> = MODULES.iter().copied().collect();
    let followed = TRACKED_PROJECTS.iter().map(|p| p.cave_module);
    let names: BTreeSet<_> = served.keys().copied().chain(followed).collect();
    let modules: Vec<_> = names
        .iter()
        .map(|name| {
            let projects = || TRACKED_PROJECTS.iter().filter(|p| p.cave_module == *name);
            let upstreams: Vec<_> = projects()
                .map(|p| json!({ "name": p.name, "github": p.github_repo, "follows": p.track_features }))
                .collect();
            json!({
                "id": id(name),
                "crate": name,
                "category": projects().next().map_or("other", |p| p.category),
                "served": served.contains_key(name),
                "health": served.get(name).copied().flatten(),
                "upstreams": upstreams,
            })
        })
        .collect();
    json!({ "total": modules.len(), "served": served.len(), "modules": modules })
}

/// The same in short, by the name of the module.
pub fn states() -> Map<String, Value> {
    let state = |(name, path): &(&str, Option<&str>)| {
        let state = json!({ "status": "served", "endpoint": path });
        (id(name).to_string(), state)
    };
    MODULES.iter().map(state).collect()
}
