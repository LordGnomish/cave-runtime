// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Who may use which route.
//!
//! What stands here is about the paths as the router has them, with the names
//! of their parameters, and not about what somebody writes into an address.
//!
//! - [`ONE_BY_ONE`] is looked at first: a method and a path. `*` is any one
//!   part of a path.
//! - [`GROUPS`] comes after that: a path and everything below it, who may read
//!   there (`GET`), and who may do anything else. The longest path counts.
//! - Whatever is in neither is for the administrator of the platform.
//!
//! A `GET` changes nothing, whoever asks. A browser sends one for every link,
//! also for one on another site, and only what changes something has to come
//! with the token of a page.
//!
//! The modules do not keep tenants apart, except the logs, a part of the
//! traces and the pages of the portal. So the roles in a tenant are for those,
//! and a module is for the roles of the whole platform. What runs something on
//! the computer, what holds the state of the cluster, and what gives rights or
//! has secrets in it is for the administrator.

use crate::sign_in::{outside, portal};
use axum::http::Method;
use cave_auth::access::Access::{self, *};

/// Who may use the route `path` with `method`.
pub fn who_may_use(method: &Method, path: &str) -> Access {
    decided(method, path).unwrap_or(PlatformAdmin)
}

/// The same; `None` if nobody has decided it.
pub fn decided(method: &Method, path: &str) -> Option<Access> {
    // HEAD is answered by the handler of GET.
    let reads = matches!(*method, Method::GET | Method::HEAD);
    let method = if reads { "GET" } else { method.as_str() };
    let one = ONE_BY_ONE
        .iter()
        .find(|(of, pattern, _)| *of == method && fits(pattern, path));
    if let Some((_, _, access)) = one {
        return Some(*access);
    }
    let around = GROUPS.iter().filter(|(group, ..)| is_below(path, group));
    let (_, read, write) = around.max_by_key(|(group, ..)| group.len())?;
    Some(if reads { *read } else { *write })
}

/// Whether the answer is a page of the portal, with scripts of its own.
pub fn is_a_page(path: &str) -> bool {
    let is_in = |group: &&str| is_below(path, group);
    path == "/" || (PAGES.iter().any(|g| is_in(g)) && !NO_PAGES.iter().any(|g| is_in(g)))
}

const PAGES: [&str; 7] = [
    "/auth",
    "/realms/{realm}/protocol/openid-connect/auth",
    "/admin",
    "/account",
    "/t",
    "/portal",
    "/attribution",
];
/// Programs ask these.
const NO_PAGES: [&str; 2] = ["/admin/realms", "/admin/v1"];

fn fits(pattern: &str, path: &str) -> bool {
    let (mut pattern, mut path) = (pattern.split('/'), path.split('/'));
    loop {
        match (pattern.next(), path.next()) {
            (None, None) => return true,
            (Some("*"), Some(_)) => {}
            (Some(one), Some(other)) if one == other => {}
            _ => return false,
        }
    }
}

fn is_below(path: &str, group: &str) -> bool {
    let rest = path.strip_prefix(group);
    rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

pub const ONE_BY_ONE: &[(&str, &str, Access)] = &[
    // ── Without a session: section 5 of docs/adr/ADR-PORTAL-AUTH-001.md ──
    // It leads to the sign-in.
    ("GET", "/", Everybody),
    ("GET", portal::LOGIN, Everybody),
    ("GET", portal::CALLBACK, Everybody),
    ("POST", portal::LOGOUT, Everybody),
    ("GET", outside::BEGIN, Everybody),
    ("GET", outside::CALLBACK, Everybody),
    ("GET", portal::ICON, Everybody),
    ("GET", "/healthz", Everybody),
    ("GET", "/readyz", Everybody),
    ("GET", "/.well-known/openid-configuration", Everybody),
    // ── These look themselves at who asks ──
    // The endpoints of the realm, which the document above names.
    (
        "GET",
        "/realms/{realm}/protocol/openid-connect/auth",
        Everybody,
    ),
    (
        "POST",
        "/realms/{realm}/protocol/openid-connect/auth",
        Everybody,
    ),
    (
        "POST",
        "/realms/{realm}/protocol/openid-connect/token",
        Everybody,
    ),
    (
        "GET",
        "/realms/{realm}/protocol/openid-connect/certs",
        Everybody,
    ),
    ("GET", super::registry::TOKEN_PATH, Everybody),
    ("POST", super::registry::TOKEN_PATH, Everybody),
    // It gives a token to whoever asks, and is in no release.
    #[cfg(feature = "developer-mode")]
    ("POST", "/api/auth/token", Everybody),
    // ── Whoever is signed in ──
    ("GET", "/api/auth/me", SignedIn),
    ("GET", "/api/auth/whoami", SignedIn),
    // It asks for the present password as well.
    ("POST", "/api/auth/password", SignedIn),
    ("GET", "/health", SignedIn),
    ("GET", "/ready", SignedIn),
    ("GET", "/livez", SignedIn),
    ("GET", "/api/health", SignedIn),
    ("GET", "/api/modules", SignedIn),
    // The parity figures.
    ("GET", "/api/parity", SignedIn),
    // A certificate with HTTP-01 (RFC 8555, section 8.3) needs this open.
    ("GET", "/.well-known/acme-challenge/{token}", SignedIn),
    // Their own password and sessions.
    ("GET", "/account/password", SignedIn),
    ("POST", "/account/password", SignedIn),
    ("POST", outside::LINK, SignedIn),
    ("POST", outside::UNLINK, SignedIn),
    ("GET", "/account/sessions", SignedIn),
    ("POST", "/account/sessions/{id}/revoke", SignedIn),
    ("POST", "/account/sessions/revoke-all", SignedIn),
    ("GET", "/api/*/health", SignedIn),
    ("GET", "/api/*/v1/health", SignedIn),
    ("GET", "/api/v1/*/health", SignedIn),
    ("GET", "/v1/health", SignedIn),
    ("GET", "/v1/sys/health", SignedIn),
    ("GET", "/version", SignedIn),
    ("GET", "/api", SignedIn),
    ("GET", "/api/v1", SignedIn),
    ("GET", "/api/user", SignedIn),
    // The sessions of the tenant. What is below it is for the platform.
    ("GET", "/admin/auth", TenantAdmin),
    // ── The registry looks closer, at what the token is for ──
    ("GET", "/v2/", Reader),
    ("POST", "/api/triggers/webhook", Writer),
    // ── These read, although their method is not GET ──
    ("POST", "/api/cosign/v1/verify", Reader),
    ("POST", "/api/cost/query", Reader),
    (
        "POST",
        "/api/docdb/databases/{db}/collections/{col}/find",
        Reader,
    ),
    ("POST", "/api/docdb/sql/translate", Reader),
    ("POST", "/api/ds/query", Reader),
    ("POST", "/api/kyverno/evaluate", Reader),
    ("POST", "/api/lint/check", Reader),
    ("POST", "/api/net/check", Reader),
    ("POST", "/api/secrets/scan", Reader),
    ("POST", "/api/sign/verify", Reader),
    ("POST", "/api/sign/verify-attest", Reader),
    ("POST", "/api/tracker/query", Reader),
    ("POST", "/api/v1/admission/review", Reader),
    ("POST", "/api/v1/query", Reader),
    ("POST", "/api/v1/query_range", Reader),
    ("POST", "/api/v1/read", Reader),
    ("POST", "/api/v1/series", Reader),
    ("POST", "/tempo/api/search", TenantReader),
    ("POST", "/v1/compile", Reader),
    ("POST", "/v1/data", Reader),
    ("POST", "/v1/data/{*path}", Reader),
    ("POST", "/v1/query", Reader),
    ("POST", "/webhook/mutate", Reader),
    ("POST", "/webhook/validate", Reader),
    // ── Rights and secrets inside a group that is open wider ──
    (
        "GET",
        "/api/cluster/clusters/{name}/kubeconfig",
        PlatformAdmin,
    ),
    ("GET", "/api/cosign/v1/keypair/{id}", PlatformAdmin),
    ("POST", "/api/cosign/v1/keypair", PlatformAdmin),
    ("POST", "/api/pam/requests/{id}/decide", PlatformAdmin),
    ("GET", "/api/runbook/approvals", Reader),
    ("POST", "/api/runbook/approvals/{id}/approve", PlatformAdmin),
    ("POST", "/api/runbook/approvals/{id}/reject", PlatformAdmin),
    ("POST", "/api/pg/backups/{id}/restore", PlatformAdmin),
    ("GET", "/api/v1/namespaces/{ns}/secrets", PlatformAdmin),
    (
        "GET",
        "/api/v1/namespaces/{ns}/secrets/{name}",
        PlatformAdmin,
    ),
    ("GET", "/api/v2.0/audit-logs", Auditor),
    (
        "GET",
        "/api/v2.0/projects/{project_name}/robots",
        PlatformAdmin,
    ),
    (
        "GET",
        "/api/v2.0/projects/{project_name}/robots/{robot_id}",
        PlatformAdmin,
    ),
    // Reports the state of the cluster, and none of what is in it.
    ("GET", "/api/etcd/parity", Reader),
    ("GET", "/api/etcd/status", Reader),
    ("GET", "/api/cri/parity", Reader),
    // What everybody together does here is not for everybody.
    ("GET", crate::metrics::PATH, PlatformAdmin),
    // ── Reads the files of the computer ──
    ("POST", "/api/container-scan/fs", PlatformAdmin),
    ("POST", "/api/container-scan/iac", PlatformAdmin),
    ("POST", "/api/container-scan/secret", PlatformAdmin),
    ("POST", "/api/scan/config", PlatformAdmin),
    ("POST", "/api/scan/filesystem", PlatformAdmin),
];

pub const GROUPS: &[(&str, Access, Access)] = &[
    // ── The portal: the pages know which tenant the session is for ──
    ("/admin", TenantAdmin, PlatformAdmin),
    ("/admin/_audit", PlatformAdmin, PlatformAdmin),
    ("/admin/_audit.json", PlatformAdmin, PlatformAdmin),
    ("/admin/adr", PlatformAdmin, PlatformAdmin),
    ("/admin/auth", PlatformAdmin, PlatformAdmin),
    ("/admin/cluster/live", PlatformAdmin, PlatformAdmin),
    ("/admin/audit", PlatformAdmin, PlatformAdmin),
    ("/admin/audit.csv", PlatformAdmin, PlatformAdmin),
    ("/admin/contributions", PlatformAdmin, PlatformAdmin),
    ("/admin/compliance", PlatformAdmin, PlatformAdmin),
    ("/admin/people", PlatformAdmin, PlatformAdmin),
    ("/admin/upstream", PlatformAdmin, PlatformAdmin),
    ("/t", TenantAdmin, PlatformAdmin),
    ("/account", TenantAdmin, PlatformAdmin),
    ("/api/bulk", TenantAdmin, TenantAdmin),
    ("/api/events", TenantAdmin, PlatformAdmin),
    ("/portal", SignedIn, PlatformAdmin),
    ("/api/portal/adrs", PlatformAdmin, PlatformAdmin),
    ("/api/portal", SignedIn, Writer),
    // Both lead to a page below /admin.
    ("/adr", SignedIn, PlatformAdmin),
    ("/upstream", SignedIn, PlatformAdmin),
    ("/attribution", Reader, PlatformAdmin),
    ("/api/v1/attribution", Reader, PlatformAdmin),
    // The sign-in: realms, identity providers, flows, users.
    ("/admin/realms", PlatformAdmin, PlatformAdmin),
    // The gateway.
    ("/admin/v1", PlatformAdmin, PlatformAdmin),
    // ── Logs and traces, which are kept by tenant ──
    ("/loki", TenantReader, TenantWriter),
    ("/loki/api/v1/index", Reader, PlatformAdmin),
    ("/otlp", TenantReader, TenantWriter),
    ("/oc", TenantReader, TenantWriter),
    ("/v1/traces", TenantReader, TenantWriter),
    ("/api/v2/spans", TenantReader, TenantWriter),
    ("/api/traces", Reader, TenantWriter),
    ("/tempo", Reader, TenantWriter),
    ("/tempo/api/search", TenantReader, TenantWriter),
    ("/api/dependencies", Reader, PlatformAdmin),
    ("/api/services", Reader, PlatformAdmin),
    ("/api/metrics", Reader, PlatformAdmin),
    ("/api/logs", Auditor, PlatformAdmin),
    // ── The cluster ──
    ("/v3", PlatformAdmin, PlatformAdmin),
    ("/api/etcd", PlatformAdmin, PlatformAdmin),
    ("/apis", Reader, PlatformAdmin),
    ("/openapi", Reader, PlatformAdmin),
    ("/api/v1/namespaces", Reader, PlatformAdmin),
    ("/api/v1/nodes", Reader, PlatformAdmin),
    ("/api/v1/persistentvolumes", Reader, PlatformAdmin),
    ("/api/v1/configmaps", Reader, PlatformAdmin),
    ("/api/v1/endpoints", Reader, PlatformAdmin),
    ("/api/v1/events", Reader, PlatformAdmin),
    ("/api/v1/limitranges", Reader, PlatformAdmin),
    ("/api/v1/persistentvolumeclaims", Reader, PlatformAdmin),
    ("/api/v1/pods", Reader, PlatformAdmin),
    ("/api/v1/replicationcontrollers", Reader, PlatformAdmin),
    ("/api/v1/resourcequotas", Reader, PlatformAdmin),
    ("/api/v1/serviceaccounts", Reader, PlatformAdmin),
    ("/api/v1/services", Reader, PlatformAdmin),
    ("/api/v1/secrets", PlatformAdmin, PlatformAdmin),
    ("/api/v1/admission", Reader, PlatformAdmin),
    ("/api/cri", PlatformAdmin, PlatformAdmin),
    ("/api/kubelet", Reader, PlatformAdmin),
    ("/api/scheduler", Reader, PlatformAdmin),
    ("/api/cluster", Reader, PlatformAdmin),
    ("/api/kamaji", Reader, PlatformAdmin),
    ("/api/net", Reader, PlatformAdmin),
    ("/api/mesh", Reader, PlatformAdmin),
    ("/api/infra", Reader, PlatformAdmin),
    ("/api/infra/plan", Reader, Writer),
    ("/api/infra/templates", Reader, Writer),
    // ── Secrets ──
    // The vault asks for a token of its own after this.
    ("/v1/auth", PlatformAdmin, PlatformAdmin),
    ("/v1/aws", PlatformAdmin, PlatformAdmin),
    ("/v1/cubbyhole", PlatformAdmin, PlatformAdmin),
    ("/v1/database", PlatformAdmin, PlatformAdmin),
    ("/v1/identity", PlatformAdmin, PlatformAdmin),
    ("/v1/kv", PlatformAdmin, PlatformAdmin),
    ("/v1/pki", PlatformAdmin, PlatformAdmin),
    ("/v1/secret", PlatformAdmin, PlatformAdmin),
    ("/v1/ssh", PlatformAdmin, PlatformAdmin),
    ("/v1/sys", PlatformAdmin, PlatformAdmin),
    ("/v1/totp", PlatformAdmin, PlatformAdmin),
    ("/v1/transit", PlatformAdmin, PlatformAdmin),
    ("/api/pam", Reader, Writer),
    ("/api/pam/audit", Auditor, PlatformAdmin),
    ("/api/pam/sessions", PlatformAdmin, PlatformAdmin),
    // ── Rules ──
    ("/v1/data", Reader, PlatformAdmin),
    ("/v1/policies", Reader, PlatformAdmin),
    ("/v1/query", Reader, PlatformAdmin),
    ("/v1/status", Reader, PlatformAdmin),
    ("/api/kyverno", Reader, PlatformAdmin),
    ("/api/policy", Reader, PlatformAdmin),
    ("/api/v1/policies", Reader, PlatformAdmin),
    ("/api/v1/violations", Reader, PlatformAdmin),
    ("/api/compliance", Reader, Writer),
    ("/api/compliance/exceptions", Reader, PlatformAdmin),
    ("/api/compliance/audit", Auditor, PlatformAdmin),
    // ── Models ──
    ("/v1/chat", Writer, Writer),
    ("/v1/models", Reader, PlatformAdmin),
    ("/api/gateway", Reader, PlatformAdmin),
    ("/api/gateway/api-keys", PlatformAdmin, PlatformAdmin),
    ("/api/gateway/gravitee", Reader, Writer),
    // What people have asked the models, and what they got.
    ("/api/gateway/logs", PlatformAdmin, PlatformAdmin),
    ("/api/ai-obs", Reader, Writer),
    // ── Artifacts ──
    ("/v2", Reader, Writer),
    ("/api/artifacts", Reader, PlatformAdmin),
    ("/api/registry", Reader, PlatformAdmin),
    ("/api/cosign", Reader, Writer),
    ("/api/v2.0", Reader, PlatformAdmin),
    ("/api/v2.0/labels", Reader, Writer),
    (
        "/api/v2.0/projects/{project_name}/repositories",
        Reader,
        Writer,
    ),
    ("/api/v2.0/robots", PlatformAdmin, PlatformAdmin),
    ("/api/nexus", Reader, PlatformAdmin),
    ("/api/nexus/repository", Reader, Writer),
    ("/pulp", Reader, Writer),
    ("/pulp/api/v3/contentguards", Reader, PlatformAdmin),
    ("/pulp/api/v3/exporters", Reader, PlatformAdmin),
    ("/pulp/api/v3/importers", Reader, PlatformAdmin),
    ("/pulp/api/v3/remotes", PlatformAdmin, PlatformAdmin),
    ("/pulp/api/v3/roles", Reader, PlatformAdmin),
    ("/pulp/api/v3/signing-services", Reader, PlatformAdmin),
    ("/s3", Reader, Writer),
    // ── Figures and dashboards ──
    ("/federate", Reader, PlatformAdmin),
    ("/render", Reader, PlatformAdmin),
    ("/api/v1/alerts", Reader, PlatformAdmin),
    ("/api/v1/label", Reader, PlatformAdmin),
    ("/api/v1/metadata", Reader, PlatformAdmin),
    ("/api/v1/metrics", Reader, PlatformAdmin),
    ("/api/v1/query", Reader, PlatformAdmin),
    ("/api/v1/query_exemplars", Reader, PlatformAdmin),
    ("/api/v1/query_range", Reader, PlatformAdmin),
    ("/api/v1/reports", Reader, PlatformAdmin),
    ("/api/v1/rules", Reader, PlatformAdmin),
    ("/api/v1/search", Reader, PlatformAdmin),
    ("/api/v1/series", Reader, PlatformAdmin),
    ("/api/v1/status", Reader, PlatformAdmin),
    ("/api/v1/targets", Reader, PlatformAdmin),
    ("/api/v1/write", Reader, Writer),
    ("/api/v1/graphite", Reader, Writer),
    ("/api/v1/influx", Reader, Writer),
    ("/api/v1/otlp", Reader, Writer),
    ("/api/v1/statsd", Reader, Writer),
    ("/api/v1/labels", Reader, Reader),
    ("/api/v1/provisioning", PlatformAdmin, PlatformAdmin),
    ("/api/v2/alerts", Reader, Writer),
    ("/api/v2/inhibits", Reader, Writer),
    ("/api/v2/silence", Reader, Writer),
    ("/api/v2/silences", Reader, Writer),
    ("/api/v2/status", Reader, Writer),
    ("/api/v2/receivers", PlatformAdmin, PlatformAdmin),
    ("/api/v2/route", PlatformAdmin, PlatformAdmin),
    ("/api/alertmanager", Reader, Writer),
    ("/api/ruler", Reader, Writer),
    ("/api/rules", Reader, Writer),
    ("/api/alerts", Reader, PlatformAdmin),
    ("/api/alert-notifications", PlatformAdmin, PlatformAdmin),
    ("/api/annotations", Reader, Writer),
    ("/api/dashboard", Reader, PlatformAdmin),
    ("/api/dashboards", Reader, Writer),
    ("/api/dashboards/id", Reader, PlatformAdmin),
    ("/api/datasources", PlatformAdmin, PlatformAdmin),
    ("/api/folders", Reader, Writer),
    ("/api/folders/{uid}/permissions", Reader, PlatformAdmin),
    ("/api/playlists", Reader, Writer),
    ("/api/search", Reader, PlatformAdmin),
    ("/api/snapshots", Reader, Writer),
    ("/api/user", SignedIn, Writer),
    ("/api/auth/keys", PlatformAdmin, PlatformAdmin),
    // The people of the server, and the sessions of whoever asks.
    ("/api/auth/users", PlatformAdmin, PlatformAdmin),
    ("/api/auth/sessions", SignedIn, SignedIn),
    ("/api/org", Reader, PlatformAdmin),
    ("/api/orgs", PlatformAdmin, PlatformAdmin),
    ("/api/serviceaccounts", PlatformAdmin, PlatformAdmin),
    ("/api/teams", Reader, PlatformAdmin),
    ("/api/users", PlatformAdmin, PlatformAdmin),
    ("/api/profiler", Reader, PlatformAdmin),
    ("/api/slo", Reader, Writer),
    ("/api/uptime", Reader, Writer),
    ("/api/status", Reader, PlatformAdmin),
    // ── Data ──
    ("/api/pg", Reader, Writer),
    ("/api/pg/users", PlatformAdmin, PlatformAdmin),
    ("/api/rdbms", Reader, Writer),
    ("/api/docdb", Reader, Writer),
    ("/api/cache", Reader, PlatformAdmin),
    ("/api/streams", Reader, Writer),
    ("/api/streams/acls", Reader, PlatformAdmin),
    ("/api/streams/pulsar/tenants", Reader, PlatformAdmin),
    ("/api/streams/quotas", Reader, PlatformAdmin),
    ("/connector-plugins", Reader, PlatformAdmin),
    ("/connectors", PlatformAdmin, PlatformAdmin),
    ("/compatibility", Reader, Reader),
    ("/config", Reader, Writer),
    ("/schemas", Reader, PlatformAdmin),
    ("/subjects", Reader, Writer),
    ("/api/backup", Reader, PlatformAdmin),
    // ── Delivery ──
    // The steps of a pipeline are programs that run on the computer.
    ("/api/build-status", Reader, Writer),
    ("/api/catalog", Reader, PlatformAdmin),
    ("/api/event-listeners", Reader, PlatformAdmin),
    ("/api/jenkins", Reader, PlatformAdmin),
    ("/api/pipeline-runs", Reader, PlatformAdmin),
    ("/api/pipelines", Reader, PlatformAdmin),
    ("/api/task-runs", Reader, PlatformAdmin),
    ("/api/tasks", Reader, PlatformAdmin),
    ("/api/triggers", Reader, PlatformAdmin),
    ("/api/deploy", Reader, Writer),
    ("/api/deploy/projects", Reader, PlatformAdmin),
    ("/api/deploy/repos", PlatformAdmin, PlatformAdmin),
    ("/api/deploy/sso", PlatformAdmin, PlatformAdmin),
    ("/api/rollouts", Reader, Writer),
    ("/api/gitops", Reader, Writer),
    ("/api/gitops/clusters", Reader, PlatformAdmin),
    ("/api/flags", Reader, PlatformAdmin),
    // Feature flags: what a program asks for, and what a person sets.
    ("/api/client", Reader, Writer),
    ("/api/frontend", Reader, Reader),
    ("/api/admin", Reader, Writer),
    ("/api/admin/api-tokens", PlatformAdmin, PlatformAdmin),
    ("/api/scaffold", Reader, PlatformAdmin),
    ("/api/workflows", Reader, PlatformAdmin),
    ("/api/chaos", Reader, PlatformAdmin),
    // The agent of cave-infra: its tools change what is there.
    ("/mcp", PlatformAdmin, PlatformAdmin),
    // ── Findings ──
    ("/api/container-scan", Reader, Writer),
    ("/api/scan", Reader, Writer),
    ("/api/dast", Reader, PlatformAdmin),
    ("/api/forensics", Reader, PlatformAdmin),
    ("/api/pii", Auditor, PlatformAdmin),
    ("/api/sbom", Reader, PlatformAdmin),
    ("/api/secrets", Reader, PlatformAdmin),
    ("/api/security", Reader, PlatformAdmin),
    ("/api/sign", Reader, Writer),
    ("/api/sign/policy", Reader, PlatformAdmin),
    ("/api/lint", Reader, PlatformAdmin),
    ("/api/vulnerabilities", Auditor, PlatformAdmin),
    ("/api/vulns", Auditor, Writer),
    ("/api/v1/bom", Reader, Writer),
    ("/api/v1/component", Reader, Writer),
    ("/api/v1/policy", Reader, PlatformAdmin),
    ("/api/v1/project", Reader, Writer),
    ("/api/v1/vulnerability", Auditor, Writer),
    // ── Work ──
    ("/api/chat", Reader, Writer),
    ("/api/crm", Reader, Writer),
    ("/api/erp", Reader, Writer),
    ("/api/erp/hr", PlatformAdmin, PlatformAdmin),
    ("/api/erp/payroll", PlatformAdmin, PlatformAdmin),
    ("/api/erp/recruitment", PlatformAdmin, PlatformAdmin),
    ("/api/devlake", Reader, PlatformAdmin),
    ("/api/incidents", Auditor, Writer),
    ("/api/oncall", Reader, Writer),
    ("/api/runbook", Reader, Writer),
    ("/api/tracker", Reader, Writer),
    ("/api/cost", Reader, Writer),
    ("/api/v1/docs-site", Reader, Writer),
    ("/api/v1/finops", Reader, Writer),
    ("/api/v1/zones", Reader, PlatformAdmin),
    ("/api/adr", PlatformAdmin, PlatformAdmin),
    ("/api/upstream", PlatformAdmin, PlatformAdmin),
    ("/api/apiserver", Reader, PlatformAdmin),
    ("/api/controller-manager", Reader, PlatformAdmin),
    ("/api/cloud-controller-manager", Reader, PlatformAdmin),
    ("/api/certs", Reader, PlatformAdmin),
    ("/api/changelog", Reader, PlatformAdmin),
    ("/api/docs", Reader, PlatformAdmin),
];
