// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The pages of a server that has nothing show nothing, and say so.

use async_trait::async_trait;
use axum::http::StatusCode;
use axum::{Router, body::Body, http::Request};
use cave_auth::jwt_middleware::JwtClaims;
use cave_portal::admin::runtime_client::{
    RuntimeClient, RuntimeError, WireOutcome, probe_data_dir_for_runtime,
};
use cave_portal::admin::state::{
    AdminState, KedaScaledObject, KubeletPod, NetEndpoint, SchedulerNode, VaultSecretMeta,
};
use cave_portal::admin::{TenantId, router};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

/// Every page with a table or with figures that is about the modules. Pages
/// about the source itself (decisions, manifests, contributions) are not here.
const PAGES: &str = include_str!("empty_server_pages.txt");

fn administrator() -> JwtClaims {
    serde_json::from_value(serde_json::json!({
        "sub": "administrator",
        "email": "administrator@example.com",
        "roles": ["platform_admin"],
        "exp": 4_102_444_800_u64,
    }))
    .expect("claims")
}

async fn page(router: &Router, path: &str) -> String {
    let mut request = Request::get(format!("{path}?tenant_id=acme"))
        .body(Body::empty())
        .unwrap();
    request.extensions_mut().insert(administrator());
    let answer = router.clone().oneshot(request).await.unwrap();
    assert_eq!(answer.status(), 200, "{path}");
    let body = axum::body::to_bytes(answer.into_body(), 1 << 24)
        .await
        .unwrap();
    String::from_utf8(body.to_vec()).unwrap()
}

/// The tables of a page, without the list of the keys that every page has.
fn tables(html: &str) -> Vec<&str> {
    let main = html.split_once("<main").expect("a main part").1;
    let main = main.split_once("</main>").expect("the end of it").0;
    main.split("<table")
        .skip(1)
        .map(|t| t.split("</table>").next().unwrap())
        .collect()
}

#[tokio::test]
async fn a_table_without_rows_says_what_would_stand_there_and_why_it_does_not() {
    let router = router(Arc::new(AdminState::default()));
    let mut wrong = Vec::new();
    let mut looked = 0;
    for path in PAGES.lines().filter(|l| !l.is_empty()) {
        let html = page(&router, path).await;
        for table in tables(&html) {
            looked += 1;
            let body = table.split_once("<tbody").map_or("", |(_, b)| b);
            let rows = body.matches("<tr").count();
            if rows != 1 || !body.contains("Nothing here") || !body.contains("not connected") {
                wrong.push(format!("{path}: {rows} rows: {:.300}", body));
            }
        }
    }
    assert!(looked > 100, "{looked}");
    assert!(wrong.is_empty(), "{}:\n{}", wrong.len(), wrong.join("\n"));
}

/// What stood on the pages of every server: users, members, machines.
#[tokio::test]
async fn nobody_and_nothing_is_made_up() {
    let router = router(Arc::new(AdminState::default()));
    let mut found = Vec::new();
    for path in PAGES.lines().filter(|l| !l.is_empty()) {
        let html = page(&router, path).await;
        for made_up in [
            "mallory",
            "acme-dev",
            "acme.local",
            "etcd-0",
            "10.244.",
            "10.0.0.4",
            "YubiKey",
            "38211",
            "d4ef5c2a",
            "prom-prod",
            "alertmanager-0",
            "fast-ssd",
            "cave-system",
            "mesh-gateway",
            "/etc/prometheus",
            "seeded",
            "fixture",
        ] {
            if html.contains(made_up) {
                found.push(format!("{path}: {made_up}"));
            }
        }
    }
    assert!(found.is_empty(), "{found:#?}");
}

/// A page whose forms and buttons nothing answers says that, and has none.
#[tokio::test]
async fn settings_that_cannot_be_kept_are_not_offered() {
    let router = router(Arc::new(AdminState::default()));
    let settings = PAGES
        .lines()
        .filter(|l| l.starts_with("/admin/auth/") || l.starts_with("/account/"));
    for path in settings {
        let html = page(&router, path).await;
        let main = html.split_once("<main").unwrap().1;
        let main = main.split_once("</main>").unwrap().0;
        assert!(!main.contains(r#"method="post""#), "{path}");
        assert!(main.contains("not connected"), "{path}");
    }
}

#[tokio::test]
async fn every_page_says_why_it_is_empty() {
    let router = router(Arc::new(AdminState::default()));
    let mut without = Vec::new();
    for path in PAGES.lines().filter(|l| !l.is_empty()) {
        let html = page(&router, path).await;
        let main = html.split_once("<main").unwrap().1;
        if !main
            .split_once("</main>")
            .unwrap()
            .0
            .contains("not connected")
        {
            without.push(path);
        }
    }
    assert!(without.is_empty(), "{without:?}");
}

#[tokio::test]
async fn what_is_not_done_is_not_noted_as_done() {
    let router = router(Arc::new(AdminState::default()));
    let request = serde_json::json!({
        "kind": "DeleteScaledObject", "targets": ["ingest"], "all_or_nothing": false,
    });
    let mut request = Request::post("/api/bulk/submit?tenant_id=acme")
        .header("content-type", "application/json")
        .body(Body::from(request.to_string()))
        .unwrap();
    request.extensions_mut().insert(administrator());
    let answer = router.clone().oneshot(request).await.unwrap();
    assert_eq!(answer.status(), StatusCode::NOT_IMPLEMENTED);
    assert!(!page(&router, "/admin/audit").await.contains("bulk/"));
}

// ── A server with a cluster ─────────────────────────────────────────────────

/// What the apiserver answers.
#[derive(Debug, Clone, Copy)]
enum Says {
    /// One of each kind.
    One,
    Nothing,
    Status(u16),
    Nonsense,
}

#[derive(Debug, Clone)]
struct Cluster(Arc<Mutex<Says>>);

impl Cluster {
    fn with(says: Says) -> (Self, Router) {
        let cluster = Self(Arc::new(Mutex::new(says)));
        let state = AdminState::default();
        state.set_runtime_client(Arc::new(cluster.clone()));
        (cluster, router(Arc::new(state)))
    }

    fn has<T>(&self, one: T) -> Result<Vec<T>, RuntimeError> {
        match *self.0.lock().unwrap() {
            Says::One => Ok(vec![one]),
            Says::Nothing => Ok(Vec::new()),
            Says::Status(code) => Err(RuntimeError::Status(StatusCode::from_u16(code).unwrap())),
            Says::Nonsense => Err(RuntimeError::Decode("this is no JSON".into())),
        }
    }
}

#[async_trait]
impl RuntimeClient for Cluster {
    async fn list_kubelet_pods(&self, tenant: &TenantId) -> Result<Vec<KubeletPod>, RuntimeError> {
        self.has(KubeletPod {
            tenant: tenant.clone(),
            node: "node-a".into(),
            pod_name: "web-0".into(),
            status: "Running",
            restart_count: 1,
        })
    }
    async fn list_scheduler_nodes(
        &self,
        tenant: &TenantId,
    ) -> Result<Vec<SchedulerNode>, RuntimeError> {
        self.has(SchedulerNode {
            tenant: tenant.clone(),
            name: "node-a".into(),
            ready: true,
            allocatable_cpu_milli: 4000,
            allocatable_mem_mib: 8192,
            taints: vec![],
        })
    }
    async fn list_net_endpoints(
        &self,
        tenant: &TenantId,
    ) -> Result<Vec<NetEndpoint>, RuntimeError> {
        self.has(NetEndpoint {
            tenant: tenant.clone(),
            identity: 0,
            namespace: "shop".into(),
            ip: "192.0.2.7".into(),
            ready: true,
        })
    }
    async fn list_keda_scaled_objects(
        &self,
        tenant: &TenantId,
    ) -> Result<Vec<KedaScaledObject>, RuntimeError> {
        self.has(KedaScaledObject {
            tenant: tenant.clone(),
            name: "ingest".into(),
            target_ref: "ingest".into(),
            min_replicas: 0,
            max_replicas: 5,
            current_replicas: 2,
            paused: false,
            triggers: vec!["kafka".into()],
        })
    }
    async fn list_vault_secrets(&self, _: &TenantId) -> Result<Vec<VaultSecretMeta>, RuntimeError> {
        Err(RuntimeError::NotWired {
            resource: "vault_secrets",
        })
    }
}

/// Of the pages, those with rows have them from the apiserver. Whatever else
/// there was to say about a pod or a node, nobody has asked for it.
#[tokio::test]
async fn a_page_makes_nothing_up_about_the_objects_of_a_cluster() {
    let (_, router) = Cluster::with(Says::One);
    let mut with_rows = BTreeMap::new();
    // What a page has asked for is there for the pages after it.
    for path in PAGES.lines().chain(PAGES.lines()).filter(|l| !l.is_empty()) {
        let html = page(&router, path).await;
        let tables = tables(&html);
        let has_rows = |table: &&&str| {
            let body = table.split_once("<tbody").map_or("", |(_, body)| body);
            body.contains("<tr") && !body.contains("colspan")
        };
        match tables.iter().filter(has_rows).count() {
            0 => {}
            n => _ = with_rows.insert(path, n),
        }
    }
    let expected = [
        // The nodes, and what runs on them.
        ("/admin/k8s-dashboard", 2),
        ("/admin/k8s-dashboard/nodes", 1),
        ("/admin/k8s-dashboard/pods", 1),
        // The ScaledObjects, and how often each trigger is there.
        ("/admin/keda", 2),
        // The endpoints.
        ("/admin/mesh", 1),
    ];
    assert_eq!(with_rows, expected.into());
    let pods = page(&router, "/admin/k8s-dashboard/pods").await;
    assert!(pods.contains("web-0") && pods.contains("node-a"));
    assert!(page(&router, "/admin/mesh").await.contains("192.0.2.7"));
}

/// The pages that ask the apiserver are connected.
#[tokio::test]
async fn a_page_of_a_cluster_says_which_reason_it_is() {
    for (says, pods, endpoints) in [
        (
            Says::Nothing,
            "The cluster has no pods of this tenant.",
            "The cluster has no endpoints of this tenant.",
        ),
        (
            Says::Status(403),
            "does not let the portal read pods",
            "let the portal read endpoints",
        ),
        (
            Says::Status(404),
            "does not know pods",
            "does not know endpoints",
        ),
        (
            Says::Status(503),
            "does not answer when it is asked for pods",
            "asked for endpoints",
        ),
        (
            Says::Nonsense,
            "does not answer when it is asked for pods",
            "asked for endpoints",
        ),
    ] {
        let (_, router) = Cluster::with(says);
        let html = page(&router, "/admin/k8s-dashboard/pods").await;
        assert!(html.contains(pods), "{says:?}");
        assert!(!html.contains("not connected"), "{says:?}");
        assert!(
            page(&router, "/admin/mesh").await.contains(endpoints),
            "{says:?}"
        );
    }
}

#[tokio::test]
async fn rows_from_an_earlier_answer_say_so() {
    let (cluster, router) = Cluster::with(Says::One);
    let before = page(&router, "/admin/k8s-dashboard/pods").await;
    assert!(before.contains("web-0") && !before.contains("from before"));
    *cluster.0.lock().unwrap() = Says::Status(503);
    let now = page(&router, "/admin/k8s-dashboard/pods").await;
    assert!(now.contains("web-0") && now.contains("What is here is from before."));
}

/// There is a cluster, and the portal cannot ask it.
#[tokio::test]
async fn a_kubeconfig_that_cannot_be_used_is_a_cluster_that_does_not_answer() {
    let folder = tempfile::tempdir().unwrap();
    std::fs::create_dir(folder.path().join("kubeconfig")).unwrap();
    std::fs::write(folder.path().join("kubeconfig/admin.kubeconfig"), "nothing").unwrap();
    let state = Arc::new(AdminState::default());
    let outcome = probe_data_dir_for_runtime(&state, Some(folder.path()));
    assert_eq!(outcome, WireOutcome::KubeconfigBroken);
    let html = page(&router(state), "/admin/k8s-dashboard/pods").await;
    assert!(html.contains("does not answer when it is asked for pods"));
    assert!(!html.contains("not connected"));
}
