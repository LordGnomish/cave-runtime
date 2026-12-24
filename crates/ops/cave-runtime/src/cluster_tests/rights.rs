// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What somebody may do who is known, on the two ports of a cluster that runs.

#[path = "../../../../compute/cave-apiserver/tests/support/routes_of.rs"]
mod routes_of;

use super::{Authority, CLUSTER, Running, administrator, code, get, message, new_cluster, send};
use crate::cluster_access;
use crate::cluster_runtime::ClusterRuntime;
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request};
use cave_apiserver::access::{Access, Identity, asked};
use reqwest::Client;
use routes_of::{filled_in, routes_of};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

const RBAC: &str = "/apis/rbac.authorization.k8s.io/v1";

/// The metadata of an object as the apiserver takes it.
fn metadata(name: &str, namespace: &str) -> Value {
    json!({ "name": name, "namespace": namespace })
}

fn rule(group: &str, resources: &[&str], verbs: &[&str]) -> Value {
    json!({
        "apiGroups": [group], "resources": resources, "verbs": verbs,
    })
}

fn role(name: &str, rules: &[Value]) -> Value {
    json!({
        "apiVersion": "rbac.authorization.k8s.io/v1", "metadata": metadata(name, ""),
        "rules": rules,
    })
}

fn binding(name: &str, role: &str, user: &str) -> Value {
    json!({
        "apiVersion": "rbac.authorization.k8s.io/v1", "metadata": metadata(name, ""),
        "subjects": [{"kind": "User", "name": user}],
        "roleRef": {
            "apiGroup": "rbac.authorization.k8s.io", "kind": "ClusterRole", "name": role,
        },
    })
}

async fn create(client: &Client, cluster: &Running, path: &str, object: &Value) -> u16 {
    let url = cluster.api(&format!("{RBAC}/{path}"));
    code(send(client, reqwest::Method::POST, &url, object).await)
}

async fn delete(client: &Client, cluster: &Running, path: &str) -> u16 {
    let url = cluster.api(&format!("{RBAC}/{path}"));
    code(super::answer(client.delete(url)).await)
}

/// Roles come and go through the port itself, and count for the next request,
/// also on a connection that is open already.
#[tokio::test]
async fn a_role_counts_from_the_request_after_it() {
    let cluster = Running::new().await;
    let admin = cluster.administrator();
    let alice = cluster.authority().certificate("alice", &[], |_| {});
    let alice = cluster.client(Some(&alice));
    // What is in a namespace needs it.
    let demo = json!({ "metadata": { "name": "demo" } });
    let namespaces = cluster.api("/api/v1/namespaces");
    let created = send(&admin, reqwest::Method::POST, &namespaces, &demo).await;
    assert_eq!(code(created), 201);
    let pods = cluster.api("/api/v1/namespaces/demo/pods");
    let may = async || code(get(&alice, &pods).await);
    assert_eq!(may().await, 403);

    let readers = role("readers", &[rule("", &["pods"], &["list"])]);
    let created = create(&admin, &cluster, "clusterroles", &readers).await;
    assert_eq!((created, may().await), (201, 403));
    let to_alice = binding("alice", "readers", "alice");
    let path = "namespaces/demo/rolebindings";
    let created = create(&admin, &cluster, path, &to_alice).await;
    assert_eq!((created, may().await), (201, 200));
    let other = cluster.api("/api/v1/namespaces/other/pods");
    assert_eq!(code(get(&alice, &other).await), 403);

    let deleted = delete(&admin, &cluster, "namespaces/demo/rolebindings/alice").await;
    assert_eq!((deleted, may().await), (200, 403));
}

/// Somebody who may write every role, and no more than that.
#[tokio::test]
async fn nobody_gives_away_more_than_they_have() {
    let cluster = Running::new().await;
    let admin = cluster.administrator();
    let keeper = cluster.authority().certificate("keeper", &[], |_| {});
    let keeper = cluster.client(Some(&keeper));
    let writes = rule("rbac.authorization.k8s.io", &["*"], &["*"]);
    let pods = rule("", &["pods"], &["get"]);
    let keepers = role(
        "keepers",
        &[
            rule("rbac.authorization.k8s.io", &["*"], &["create"]),
            pods.clone(),
        ],
    );
    assert_eq!(
        create(&admin, &cluster, "clusterroles", &keepers).await,
        201
    );
    let bound = binding("keeper", "keepers", "keeper");
    assert_eq!(
        create(&admin, &cluster, "clusterrolebindings", &bound).await,
        201
    );

    for (path, object, expected) in [
        (
            "clusterroles",
            role("less", std::slice::from_ref(&pods)),
            201,
        ),
        ("clusterroles", role("more", &[pods, writes]), 403),
        (
            "clusterroles",
            role("all", &[rule("*", &["*"], &["*"])]),
            403,
        ),
        (
            "clusterrolebindings",
            binding("less", "less", "keeper"),
            201,
        ),
        (
            "clusterrolebindings",
            binding("all", "cluster-admin", "keeper"),
            403,
        ),
        (
            "namespaces/demo/rolebindings",
            binding("all", "cluster-admin", "keeper"),
            403,
        ),
    ] {
        let answer = create(&keeper, &cluster, path, &object).await;
        assert_eq!(answer, expected, "{path} {object}");
    }
    assert_eq!(
        code(get(&keeper, &cluster.api("/api/v1/secrets")).await),
        403
    );
}

/// The other certificates that `init` makes are in the group of the
/// administrator, and have no role yet.
#[tokio::test]
async fn a_component_is_not_the_administrator() {
    let cluster = Running::new().await;
    for name in ["scheduler", "controller-manager", "kubelet"] {
        let client = cluster.client(Some(&cluster.certificate_of(name)));
        for path in ["/api/v1/nodes", "/api/v1/secrets", "/api"] {
            let refused = get(&client, &cluster.api(path)).await;
            assert_eq!(refused.as_ref().unwrap().0, 403, "{name} {path}");
            let message = message(refused);
            assert!(message.contains(&format!("\"system:{name}\"")), "{message}");
        }
        assert_eq!(
            code(get(&client, &cluster.etcd("/healthz")).await),
            403,
            "{name}"
        );
    }
}

/// etcd holds everything, and no role gives it.
#[tokio::test]
async fn etcd_is_for_those_who_may_have_everything() {
    let cluster = Running::new().await;
    let own = format!("cave-cluster:{CLUSTER}");
    let certificate = |user: &str, group: &str| {
        let identity = cluster.authority().certificate(user, &[group], |_| {});
        cluster.client(Some(&identity))
    };
    let all = rule("*", &["*"], &["*"]);
    let admin = cluster.administrator();
    assert_eq!(
        create(&admin, &cluster, "clusterroles", &role("all", &[all])).await,
        201
    );
    let bound = binding("alice", "all", "alice");
    assert_eq!(
        create(&admin, &cluster, "clusterrolebindings", &bound).await,
        201
    );
    for (user, group, expected) in [
        ("anybody", "system:masters", 200),
        ("system:admin", &*own, 200),
        ("system:cave-peer:1", "system:cave-peers", 200),
        ("alice", &*own, 403),
        ("system:admin", "cave-cluster:another", 403),
        ("system:admin", "system:nodes", 403),
        ("system:node:n1", "system:nodes", 403),
        ("system:cave-peer:1", "system:nodes", 403),
        ("alice", "system:cave-peers", 403),
    ] {
        let client = certificate(user, group);
        for path in ["/healthz", "/api/etcd/health", "/api/etcd/v3/version"] {
            let answer = get(&client, &cluster.etcd(path)).await;
            assert_eq!(
                answer.as_ref().unwrap().0,
                expected,
                "{user} {group} {path}"
            );
            if expected == 403 {
                let expected = format!("forbidden: User {user:?} cannot use etcd");
                assert_eq!(message(answer), expected);
            }
        }
    }
}

// ── Every route there is ─────────────────────────────────────────────────────

/// The routes of the two ports, before anything stands in front of them.
async fn routes() -> (TempDir, ClusterRuntime, Router, Router) {
    let folder = TempDir::new().unwrap();
    new_cluster(folder.path());
    let runtime = ClusterRuntime::load(Some(folder.path())).await;
    let runtime = runtime.unwrap().unwrap();
    let apiserver = runtime.routes_of_the_apiserver(None);
    let etcd = runtime.routes_of_etcd(None);
    (folder, runtime, apiserver, etcd)
}

/// The code of the answer to `who`, as if they had come over a connection.
async fn asks(routes: &Router, who: Option<&Identity>, method: &Method, path: &str) -> u16 {
    let mut request = Request::builder().method(method).uri(path);
    if let Some(who) = who {
        let caller = crate::cluster_tls::Caller::who_is(who.clone());
        request = request.extension(caller);
    }
    let request = request.body(Body::empty()).unwrap();
    routes
        .clone()
        .oneshot(request)
        .await
        .unwrap()
        .status()
        .as_u16()
}

/// Whoever adds a route to the port has to say who may use it.
#[tokio::test]
async fn every_route_at_the_apiserver_has_a_decision() {
    let (_folder, runtime, routes, _) = routes().await;
    let all = routes_of(&routes);
    // Those of cave-apiserver and those of this program.
    for path in [
        "/api/v1/pods",
        "/livez",
        "/raft/rpc",
        "/api/v1/cluster/propose",
    ] {
        assert!(all.contains_key(path), "{path}");
    }
    let mut unknown = Vec::new();
    for (path, methods) in &all {
        for method in methods {
            if asked(method, &filled_in(path).parse().unwrap()).is_none() {
                unknown.push(format!("{method} {path}"));
            }
        }
    }
    assert!(unknown.is_empty(), "no decision about {unknown:#?}");

    // And the decision stands in front of each of them.
    let open = [
        ("GET", "/healthz"),
        ("GET", "/livez"),
        ("GET", "/readyz"),
        ("GET", "/version"),
        ("GET", "/api/v1/bootstrap/ca"),
        ("POST", "/api/v1/bootstrap/join"),
        ("POST", "/api/v1/certificatesigningrequests"),
    ];
    let guarded = cluster_access::apiserver(routes, Access::new(runtime.apiserver_store.clone()));
    let without_a_role = Identity {
        user: "alice".into(),
        groups: vec![],
    };
    for (path, methods) in &all {
        for method in methods {
            let as_get = if method == Method::HEAD {
                "GET"
            } else {
                method.as_str()
            };
            let path = filled_in(path);
            let is_open = open.contains(&(as_get, &*path));
            let nobody = asks(&guarded, None, method, &path).await;
            let alice = asks(&guarded, Some(&without_a_role), method, &path).await;
            if is_open {
                // The two POST go on to the route, which misses a body.
                assert!(![401, 403].contains(&nobody), "{method} {path}: {nobody}");
                assert_eq!(nobody, alice, "{method} {path}");
            } else {
                assert_eq!((nobody, alice), (401, 403), "{method} {path}");
            }
        }
    }
    for path in [
        "/nowhere",
        "/api/v1/gadgets",
        "/metrics",
        "/api/etcd/health",
    ] {
        assert_eq!(
            asks(&guarded, None, &Method::GET, path).await,
            401,
            "{path}"
        );
        let admin = asks(&guarded, Some(&administrator()), &Method::GET, path).await;
        assert_eq!(admin, 404, "{path}");
    }
}

#[tokio::test]
async fn every_route_of_etcd_is_behind_one_question() {
    let (_folder, _runtime, _, routes) = routes().await;
    let all = routes_of(&routes);
    assert!(all.contains_key("/healthz") && all.len() > 40, "{all:?}");
    let guarded = cluster_access::etcd(routes, CLUSTER);
    let known = Identity {
        user: "alice".into(),
        groups: vec![format!("cave-cluster:{CLUSTER}")],
    };
    for (path, methods) in &all {
        for method in methods {
            assert_eq!(
                asks(&guarded, None, method, path).await,
                401,
                "{method} {path}"
            );
            let alice = asks(&guarded, Some(&known), method, path).await;
            assert_eq!(alice, 403, "{method} {path}");
        }
    }
    assert_eq!(asks(&guarded, None, &Method::GET, "/nowhere").await, 401);
}

/// Before it can be asked, a certificate from before the start is checked by
/// the same authority: a cluster has one, and keeps it.
#[tokio::test]
async fn a_certificate_of_one_cluster_is_none_of_another() {
    let (one, other) = (Running::new().await, Running::new().await);
    let identity = Authority::of(one.folder.path()).certificate("a", &["system:masters"], |_| {});
    let client = other.client(Some(&identity));
    assert!(get(&client, &other.api("/healthz")).await.is_err());
    assert!(get(&client, &other.etcd("/healthz")).await.is_err());
}

/// An object that is made by an update or an apply takes the right to create
/// (`endpoints/handlers/update.go` and `patch.go`, `withAuthorization`).
#[tokio::test]
async fn to_make_an_object_takes_the_right_to_create() {
    let cluster = Running::new().await;
    let admin = cluster.administrator();
    let alice = cluster.authority().certificate("alice", &[], |_| {});
    let alice = cluster.client(Some(&alice));
    let changers = role("changers", &[rule("", &["services"], &["update", "patch"])]);
    create(&admin, &cluster, "clusterroles", &changers).await;
    let path = "namespaces/default/rolebindings";
    let bound = binding("alice", "changers", "alice");
    assert_eq!(create(&admin, &cluster, path, &bound).await, 201);

    let service = |name: &str| {
        json!({
            "apiVersion": "v1", "kind": "Service", "metadata": { "name": name },
            "spec": { "ports": [{ "port": 80 }] },
        })
    };
    let services = cluster.api("/api/v1/namespaces/default/services");
    let put = async |name: &str| {
        let url = format!("{services}/{name}");
        send(&alice, reqwest::Method::PUT, &url, &service(name)).await
    };
    let apply = async |name: &str| {
        let request = alice.patch(format!("{services}/{name}?fieldManager=alice"));
        let request = request.header("content-type", "application/apply-patch+yaml");
        super::answer(request.body(service(name).to_string())).await
    };
    for refused in [put("a").await, apply("a").await] {
        assert_eq!(refused.as_ref().unwrap().0, 403);
        let message = super::message(refused);
        assert!(
            message.contains("\"alice\" cannot create resource \"services\""),
            "{message}"
        );
    }
    let made = send(&admin, reqwest::Method::POST, &services, &service("a")).await;
    assert_eq!(code(made), 201);
    assert_eq!((code(put("a").await), code(apply("a").await)), (200, 200));

    let makers = role("makers", &[rule("", &["services"], &["create"])]);
    create(&admin, &cluster, "clusterroles", &makers).await;
    create(
        &admin,
        &cluster,
        path,
        &binding("alice-too", "makers", "alice"),
    )
    .await;
    assert_eq!((code(put("b").await), code(apply("c").await)), (201, 201));
}

/// A parameter that is there twice has the value of the first one.
#[tokio::test]
async fn who_may_list_gets_a_list() {
    let cluster = Running::new().await;
    let admin = cluster.administrator();
    let alice = cluster.authority().certificate("alice", &[], |_| {});
    let alice = cluster.client(Some(&alice));
    let readers = role("readers", &[rule("", &["pods"], &["list"])]);
    create(&admin, &cluster, "clusterroles", &readers).await;
    let bound = binding("alice", "readers", "alice");
    create(&admin, &cluster, "clusterrolebindings", &bound).await;
    let pods = "/api/v1/pods?timeoutSeconds=1&resourceVersion=0";
    let url = cluster.api(&format!("{pods}&watch=false&watch=true"));
    let (status, list) = get(&alice, &url).await.unwrap();
    assert_eq!((status, &list["kind"]), (200, &json!("PodList")));
    let url = cluster.api(&format!("{pods}&watch=true&watch=false"));
    assert_eq!(code(get(&alice, &url).await), 403);
}

/// Roles come in every form that the apiserver takes, and are looked at in it.
#[tokio::test]
async fn a_role_can_be_written_in_yaml() {
    let cluster = Running::new().await;
    let admin = cluster.administrator();
    let keeper = cluster.authority().certificate("keeper", &[], |_| {});
    let keeper = cluster.client(Some(&keeper));
    let keepers = [
        rule("rbac.authorization.k8s.io", &["*"], &["create"]),
        rule("", &["pods"], &["get"]),
    ];
    create(&admin, &cluster, "clusterroles", &role("keepers", &keepers)).await;
    let bound = binding("keeper", "keepers", "keeper");
    create(&admin, &cluster, "clusterrolebindings", &bound).await;

    let roles = cluster.api(&format!("{RBAC}/namespaces/default/roles"));
    let written = async |verbs: &str| {
        let yaml = format!(
            "metadata: {{ name: a }}\nx: &rule {{ resources: [pods], verbs: [{verbs}] }}\n\
             rules:\n- <<: *rule\n  apiGroups: ['']\n"
        );
        let request = keeper
            .post(&roles)
            .header("content-type", "application/yaml");
        code(super::answer(request.body(yaml)).await)
    };
    assert_eq!(written("get, delete").await, 403);
    assert_eq!(written("get").await, 201);
}

/// However much a rule names, whether its writer has it is soon known.
#[tokio::test]
async fn a_rule_that_names_very_much_is_soon_looked_at() {
    let cluster = Running::new().await;
    let admin = cluster.administrator();
    let keeper = cluster.authority().certificate("keeper", &[], |_| {});
    let keeper = cluster.client(Some(&keeper));
    let writes = rule("rbac.authorization.k8s.io", &["*"], &["create"]);
    let pods = rule("", &["pods"], &["get", "list"]);
    let keepers = role("keepers", &[writes, pods]);
    create(&admin, &cluster, "clusterroles", &keepers).await;
    let bound = binding("keeper", "keepers", "keeper");
    create(&admin, &cluster, "clusterrolebindings", &bound).await;

    let names: Vec<String> = (0..130).map(|i| format!("n{i}")).collect();
    let much = json!({ "apiGroups": names, "resources": names, "verbs": names });
    let from = std::time::Instant::now();
    let answer = create(&keeper, &cluster, "clusterroles", &role("much", &[much])).await;
    assert_eq!(answer, 403);
    // What a single rule covers is not taken apart.
    let named = json!({
        "apiGroups": [""], "resources": ["pods"], "verbs": ["get", "list"],
        "resourceNames": (0..20_000).map(|i| format!("n{i}")).collect::<Vec<_>>(),
    });
    let answer = create(&keeper, &cluster, "clusterroles", &role("named", &[named])).await;
    assert_eq!(answer, 201);
    assert!(from.elapsed().as_secs() < 20, "{:?}", from.elapsed());
}
