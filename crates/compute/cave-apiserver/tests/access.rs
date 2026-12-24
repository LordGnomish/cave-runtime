// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Who may do what at the apiserver: the one function that decides.

#[path = "support/routes_of.rs"]
mod routes_of;

use axum::extract::MatchedPath;
use axum::http::{Method, Request, StatusCode, Uri};
use axum::response::IntoResponse;
use cave_apiserver::access::{asked, Access, Asked, Decision, Identity};
use cave_apiserver::resources::{
    AggregationRule, ClusterRole, ClusterRoleBinding, ConfigMap, Node, NodeSpec, NodeStatus,
    ObjectMeta, PolicyRule, Resource, Role, RoleBinding, RoleRef, Subject,
};
use cave_apiserver::store::ResourceStore;
use routes_of::{filled_in, routes_of};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use tower::ServiceExt;

const RBAC: &str = "rbac.authorization.k8s.io";

// ── What the tests are made of ───────────────────────────────────────────────

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| value.to_string()).collect()
}

fn someone(user: &str, groups: &[&str]) -> Identity {
    Identity {
        user: user.into(),
        groups: strings(groups),
    }
}

fn alice() -> Identity {
    someone("alice", &["developers"])
}

/// `verbs` on `resources` of the API group `group`.
fn rule(group: &str, resources: &[&str], verbs: &[&str]) -> PolicyRule {
    PolicyRule {
        api_groups: strings(&[group]),
        resources: strings(resources),
        verbs: strings(verbs),
        ..Default::default()
    }
}

fn paths(urls: &[&str], verbs: &[&str]) -> PolicyRule {
    PolicyRule {
        non_resource_urls: strings(urls),
        verbs: strings(verbs),
        ..Default::default()
    }
}

fn everything() -> Vec<PolicyRule> {
    vec![rule("*", &["*"], &["*"]), paths(&["*"], &["*"])]
}

fn cluster_role(name: &str, rules: Vec<PolicyRule>) -> ClusterRole {
    ClusterRole {
        api_version: format!("{RBAC}/v1"),
        kind: "ClusterRole".into(),
        metadata: ObjectMeta::new(name, ""),
        rules,
        aggregation_rule: None,
    }
}

fn role(name: &str, namespace: &str, rules: Vec<PolicyRule>) -> Role {
    Role {
        api_version: format!("{RBAC}/v1"),
        kind: "Role".into(),
        metadata: ObjectMeta::new(name, namespace),
        rules,
    }
}

fn role_ref(kind: &str, name: &str) -> RoleRef {
    RoleRef {
        api_group: RBAC.into(),
        kind: kind.into(),
        name: name.into(),
    }
}

fn user(name: &str) -> Subject {
    Subject {
        kind: "User".into(),
        name: name.into(),
        namespace: None,
        api_group: Some(RBAC.into()),
    }
}

fn group(name: &str) -> Subject {
    Subject {
        kind: "Group".into(),
        ..user(name)
    }
}

fn cluster_binding(name: &str, to: RoleRef, subject: Subject) -> ClusterRoleBinding {
    ClusterRoleBinding {
        api_version: format!("{RBAC}/v1"),
        kind: "ClusterRoleBinding".into(),
        metadata: ObjectMeta::new(name, ""),
        subjects: vec![subject],
        role_ref: to,
    }
}

fn binding(name: &str, namespace: &str, to: RoleRef, subject: Subject) -> RoleBinding {
    RoleBinding {
        api_version: format!("{RBAC}/v1"),
        kind: "RoleBinding".into(),
        metadata: ObjectMeta::new(name, namespace),
        subjects: vec![subject],
        role_ref: to,
    }
}

fn node(name: &str, namespace: &str) -> Node {
    Node {
        api_version: "v1".into(),
        kind: "Node".into(),
        metadata: ObjectMeta::new(name, namespace),
        spec: NodeSpec::default(),
        status: NodeStatus::default(),
    }
}

/// A store, and what decides about it.
struct Cluster {
    store: Arc<ResourceStore>,
    access: Access,
}

impl Cluster {
    fn new() -> Self {
        let store = cave_apiserver::new_state();
        let access = Access::new(store.clone());
        Self { store, access }
    }

    /// Everything that `rules` give, for alice: in `namespace`, or for `""` in
    /// the whole cluster.
    fn where_alice_has(rules: Vec<PolicyRule>, namespace: &str) -> Self {
        let this = Self::new();
        this.put(Resource::ClusterRole(cluster_role("of-alice", rules)));
        let to = role_ref("ClusterRole", "of-alice");
        this.put(if namespace.is_empty() {
            Resource::ClusterRoleBinding(cluster_binding("alice", to, user("alice")))
        } else {
            Resource::RoleBinding(binding("alice", namespace, to, user("alice")))
        });
        this
    }

    fn put(&self, resource: Resource) {
        self.store.create(resource).unwrap();
    }

    /// The answer to a request without a body: 200 if it goes on.
    fn asks(&self, who: Option<&Identity>, method: &str, path: &str) -> u16 {
        self.sends(who, method, path, &Value::Null).0
    }

    /// The answer to a request, and the message in it if it does not go on.
    fn sends(
        &self,
        who: Option<&Identity>,
        method: &str,
        path: &str,
        body: &Value,
    ) -> (u16, String) {
        let method = method.parse().unwrap();
        let refusal = match self.access.decide(who, &method, &uri(path)) {
            Decision::Allowed | Decision::AllowedTo(_) => return (200, String::new()),
            Decision::AllowedFor(check) => {
                match check.examine("application/json", body.to_string().as_bytes()) {
                    Ok(()) => return (200, String::new()),
                    Err(refusal) => refusal,
                }
            }
            Decision::Refused(refusal) => refusal,
        };
        (refusal.code().as_u16(), refusal.message().to_owned())
    }
}

fn uri(path: &str) -> Uri {
    path.parse().unwrap()
}

fn body(object: impl serde::Serialize) -> Value {
    serde_json::to_value(object).unwrap()
}

/// What a request asks for, as `<verb> <group>/<resource>[/<subresource>]
/// <namespace> <name>` or `<verb> <path>`.
fn what(method: &str, path: &str) -> String {
    match asked(&method.parse().unwrap(), &uri(path)) {
        None => "unknown".into(),
        Some(Asked::Path { verb, path }) => format!("{verb} {path}"),
        Some(Asked::Resource(a)) => {
            let mut resource = a.resource;
            if !a.subresource.is_empty() {
                resource += &format!("/{}", a.subresource);
            }
            format!(
                "{} {}/{} {:?} {:?}",
                a.verb, a.group, resource, a.namespace, a.name
            )
        }
    }
}

// ── What a request asks for ──────────────────────────────────────────────────

/// The table of the Kubernetes documentation, "Determine the request verb",
/// and `staging/src/k8s.io/apiserver/pkg/endpoints/request/requestinfo.go`.
#[test]
fn a_request_is_a_verb_on_a_resource_or_on_a_path() {
    let deployment = "/apis/apps/v1/namespaces/demo/deployments/web";
    let deployments = "/apis/apps/v1/namespaces/demo/deployments";
    for (method, path, expected) in [
        ("GET", deployment, r#"get apps/deployments "demo" "web""#),
        ("HEAD", deployment, r#"get apps/deployments "demo" "web""#),
        ("PUT", deployment, r#"update apps/deployments "demo" "web""#),
        (
            "PATCH",
            deployment,
            r#"patch apps/deployments "demo" "web""#,
        ),
        (
            "DELETE",
            deployment,
            r#"delete apps/deployments "demo" "web""#,
        ),
        ("GET", deployments, r#"list apps/deployments "demo" """#),
        ("HEAD", deployments, r#"list apps/deployments "demo" """#),
        ("POST", deployments, r#"create apps/deployments "demo" """#),
        (
            "DELETE",
            deployments,
            r#"deletecollection apps/deployments "demo" """#,
        ),
        (
            "GET",
            "/apis/apps/v1/deployments",
            r#"list apps/deployments "" """#,
        ),
        (
            "PUT",
            "/apis/apps/v1/namespaces/demo/deployments/web/scale",
            r#"update apps/deployments/scale "demo" "web""#,
        ),
        (
            "GET",
            "/api/v1/namespaces/demo/pods/web/status",
            r#"get /pods/status "demo" "web""#,
        ),
        ("GET", "/api/v1/nodes/n1", r#"get /nodes "" "n1""#),
        (
            "PATCH",
            "/api/v1/namespaces/demo/status",
            r#"patch /namespaces/status "demo" "demo""#,
        ),
        (
            "POST",
            "/api/v1/namespaces/demo/pods/web/eviction",
            r#"create /pods/eviction "demo" "web""#,
        ),
        ("GET", "/api/v1/namespaces", r#"list /namespaces "" """#),
        // A namespace is in itself, for rules that are bound in it.
        (
            "DELETE",
            "/api/v1/namespaces/demo",
            r#"delete /namespaces "demo" "demo""#,
        ),
        (
            "GET",
            "/api/v1/certificatesigningrequests/csr-1",
            r#"get /certificatesigningrequests "" "csr-1""#,
        ),
        // Names are read like the router reads them.
        (
            "GET",
            "/apis/rbac.authorization.k8s.io/v1/clusterroles/system%3Aviewer",
            r#"get rbac.authorization.k8s.io/clusterroles "" "system:viewer""#,
        ),
        (
            "GET",
            "/api/v1/namespaces/a%2Fb/pods",
            r#"list /pods "a/b" """#,
        ),
        // A path that is no resource has the method for its verb.
        ("GET", "/healthz", "get /healthz"),
        ("HEAD", "/version", "head /version"),
        ("GET", "/api/v1", "get /api/v1"),
        (
            "GET",
            "/api/v1/cluster/members",
            "get /api/v1/cluster/members",
        ),
        ("POST", "/raft/rpc", "post /raft/rpc"),
        // A method that Kubernetes has no verb for.
        ("OPTIONS", deployment, r#" apps/deployments "demo" "web""#),
        ("get", deployment, r#" apps/deployments "demo" "web""#),
    ] {
        assert_eq!(what(method, path), expected, "{method} {path}");
    }
}

#[test]
fn a_list_that_watches_is_a_watch() {
    let pods = "/api/v1/namespaces/demo/pods";
    for (query, verb) in [
        ("", "list"),
        ("?watch=true", "watch"),
        ("?watch=1", "watch"),
        ("?watch", "watch"),
        ("?watch=yes", "watch"),
        ("?%77atch=true", "watch"),
        ("?limit=5&watch=true", "watch"),
        ("?watch=false", "list"),
        ("?watch=False", "list"),
        ("?watch=0", "list"),
        ("?Watch=true", "list"),
        ("?watching=true", "list"),
        // The first one counts.
        ("?watch=false&watch=true", "list"),
        ("?watch=true&watch=false", "watch"),
    ] {
        let expected = format!(r#"{verb} /pods "demo" """#);
        assert_eq!(what("GET", &format!("{pods}{query}")), expected, "{query}");
    }
    // What names an object reads that one (`NewRequestInfo` in requestinfo.go).
    let one = what("GET", "/api/v1/namespaces/demo/pods/web?watch=true");
    assert_eq!(one, r#"get /pods "demo" "web""#);
    let created = what("POST", "/api/v1/namespaces/demo/pods?watch=true");
    assert_eq!(created, r#"create /pods "demo" """#);
}

/// Whoever adds a route has to say who may use it.
#[test]
fn every_route_of_the_router_is_known() {
    let routes = routes_of(&cave_apiserver::router(cave_apiserver::new_state()));
    let of_pods = &routes["/api/v1/namespaces/{ns}/pods"];
    let expected = [Method::GET, Method::HEAD, Method::POST, Method::DELETE];
    assert!(expected.iter().all(|method| of_pods.contains(method)));
    assert_eq!(of_pods.len(), expected.len(), "{of_pods:?}");
    assert!(routes.len() >= 80, "{} routes", routes.len());

    let mut unknown = Vec::new();
    for (path, methods) in &routes {
        for method in methods {
            if asked(method, &uri(&filled_in(path))).is_none() {
                unknown.push(format!("{method} {path}"));
            }
        }
    }
    assert!(unknown.is_empty(), "no decision about {unknown:#?}");
}

/// What the router would answer has a decision, however the path is written,
/// and a decision is about what the router has.
#[tokio::test]
async fn paths_are_compared_like_the_router_does_it() {
    let router = cave_apiserver::router(cave_apiserver::new_state());
    let written: Vec<String> = routes_of(&router).keys().map(|p| filled_in(p)).collect();
    // Says whether there is a route, and does not run it.
    let router = router.layer(axum::middleware::from_fn(
        |route: Option<MatchedPath>, _: axum::extract::Request, _: axum::middleware::Next| async move {
            match route {
                Some(_) => StatusCode::OK,
                None => StatusCode::NOT_FOUND,
            }
        },
    ));
    let mut asked_for = 0;
    for path in &written {
        let (above, last) = path.rsplit_once('/').unwrap();
        let first = &path[1..2];
        let encoded = format!("/%{:02x}{}", first.as_bytes()[0], &path[2..]);
        for variant in [
            path.clone(),
            format!("{path}/"),
            format!("{path}//"),
            format!("/{path}"),
            format!("{above}//{last}"),
            format!("{path}%2f"),
            format!("{path}%2F.."),
            format!("{path}/.."),
            format!("{path}/."),
            format!("{path};x"),
            format!("{path}?x=/"),
            format!("{path}/status"),
            format!("{path}/more"),
            path.to_uppercase(),
            encoded,
        ] {
            let request = Request::get(&variant).body(axum::body::Body::empty());
            let answer = router.clone().oneshot(request.unwrap()).await.unwrap();
            let has_route = answer.status() == StatusCode::OK;
            let known = asked(&Method::GET, &uri(&variant));
            // The paths that the program adds are in the function, not here.
            assert_eq!(known.is_some(), has_route, "{variant}: {known:?}");
            asked_for += 1;
        }
    }
    assert!(asked_for > 1000, "{asked_for}");
}

/// The router cannot read such a name either.
#[test]
fn a_name_that_is_not_text_is_not_known() {
    assert_eq!(what("GET", "/api/v1/nodes/%ff"), "unknown");
    // What is not a pair of digits stays as it is.
    assert_eq!(what("GET", "/api/v1/nodes/%zz"), r#"get /nodes "" "%zz""#);
}

// ── Nobody ───────────────────────────────────────────────────────────────────

const OPEN: &[(&str, &str)] = &[
    ("GET", "/healthz"),
    ("GET", "/livez"),
    ("GET", "/readyz"),
    ("GET", "/version"),
    ("GET", "/api/v1/bootstrap/ca"),
    ("POST", "/api/v1/bootstrap/join"),
    ("POST", "/api/v1/certificatesigningrequests"),
];

#[test]
fn nobody_may_do_what_is_on_a_short_list() {
    let cluster = Cluster::new();
    for (method, path) in OPEN {
        assert_eq!(cluster.asks(None, method, path), 200, "{method} {path}");
        // What everybody may do needs no role either.
        let without_a_role = cluster.asks(Some(&alice()), method, path);
        assert_eq!(without_a_role, 200, "{method} {path}");
    }
    // The router answers HEAD with the route for GET, without the body.
    assert_eq!(cluster.asks(None, "HEAD", "/healthz"), 200);
    assert_eq!(cluster.asks(None, "GET", "/healthz?verbose"), 200);
}

#[test]
fn nobody_may_do_anything_else() {
    let cluster = Cluster::new();
    // A role for whoever is not known changes nothing.
    cluster.put(Resource::ClusterRole(cluster_role("all", everything())));
    for (name, subject) in [
        ("a", user("system:anonymous")),
        ("b", group("system:unauthenticated")),
        ("c", group("system:authenticated")),
        ("d", user("")),
    ] {
        let to = role_ref("ClusterRole", "all");
        cluster.put(Resource::ClusterRoleBinding(cluster_binding(
            name, to, subject,
        )));
    }
    let mut asked_for = Vec::new();
    for (_, path) in OPEN {
        for method in ["GET", "POST", "PUT", "PATCH", "DELETE", "OPTIONS", "TRACE"] {
            if !OPEN.contains(&(method, path)) {
                asked_for.push((method, path.to_string()));
            }
        }
        for near in [
            format!("{path}/"),
            format!("{path}//"),
            format!("/{path}"),
            format!("{path}%2f"),
            format!("{path}%2f.."),
            format!("{path}/x"),
            format!("{path};x"),
            format!("{path}x"),
            path.to_uppercase(),
            path.replacen("/", "/%2f", 1),
            path.replacen("/", "/./", 1),
        ] {
            asked_for.extend([("GET", near.clone()), ("POST", near)]);
        }
    }
    asked_for.extend([("get", "/healthz".into()), ("Get", "/healthz".into())]);
    asked_for.extend([("HEAD", "/api/v1/bootstrap/join".into())]);
    asked_for.extend([("GET", "*".into()), ("CONNECT", "/healthz".into())]);
    asked_for.extend([("GET", "/nowhere".into())]);
    let router = cave_apiserver::router(cluster.store.clone());
    for (path, methods) in routes_of(&router) {
        let open = |m: &Method| OPEN.contains(&(m.as_str(), &*path));
        let get_is_open = open(&Method::GET);
        for method in methods {
            if open(&method) || (method == Method::HEAD && get_is_open) {
                continue;
            }
            let method: &str = match method.as_str() {
                "GET" => "GET",
                "HEAD" => "HEAD",
                "POST" => "POST",
                "PUT" => "PUT",
                "PATCH" => "PATCH",
                "DELETE" => "DELETE",
                other => panic!("{other}"),
            };
            asked_for.push((method, filled_in(&path)));
        }
    }
    assert!(asked_for.len() > 200, "{}", asked_for.len());
    for (method, path) in asked_for {
        assert_eq!(cluster.asks(None, method, &path), 401, "{method} {path}");
    }
}

/// A `Status`, as Kubernetes sends it ("Response Status Kind" in its API
/// conventions).
#[tokio::test]
async fn a_refusal_has_the_form_of_a_status() {
    let cluster = Cluster::new();
    let pods = uri("/api/v1/namespaces/demo/pods/web");
    for (who, expected) in [
        (
            None,
            json!({
                "kind": "Status", "apiVersion": "v1", "metadata": {}, "status": "Failure",
                "message": "Unauthorized", "reason": "Unauthorized", "code": 401,
            }),
        ),
        (
            Some(alice()),
            json!({
                "kind": "Status", "apiVersion": "v1", "metadata": {}, "status": "Failure",
                "message": "pods \"web\" is forbidden: User \"alice\" cannot delete resource \
                            \"pods\" in API group \"\" in the namespace \"demo\"",
                "reason": "Forbidden", "details": {"name": "web", "kind": "pods"}, "code": 403,
            }),
        ),
    ] {
        let decision = cluster.access.decide(who.as_ref(), &Method::DELETE, &pods);
        let Decision::Refused(refusal) = decision else {
            panic!("it goes on")
        };
        let answer = refusal.into_response();
        assert_eq!(answer.status().as_u16(), expected["code"]);
        assert_eq!(answer.headers()["content-type"], "application/json");
        let body = axum::body::to_bytes(answer.into_body(), 10_000).await;
        let body: Value = serde_json::from_slice(&body.unwrap()).unwrap();
        assert_eq!(body, expected);
    }
}

// ── Rules ────────────────────────────────────────────────────────────────────

/// The message names who, what and where, as Kubernetes does it
/// (`apiserver/pkg/endpoints/handlers/responsewriters/errors.go`).
#[test]
fn a_refusal_names_the_user_the_verb_and_the_resource() {
    let cluster = Cluster::new();
    for (method, path, expected) in [
        (
            "GET",
            "/apis/apps/v1/namespaces/demo/deployments",
            "deployments.apps is forbidden: User \"alice\" cannot list resource \"deployments\" \
             in API group \"apps\" in the namespace \"demo\"",
        ),
        (
            "GET",
            "/api/v1/nodes/n1",
            "nodes \"n1\" is forbidden: User \"alice\" cannot get resource \"nodes\" in API \
             group \"\" at the cluster scope",
        ),
        (
            "PUT",
            "/apis/apps/v1/namespaces/demo/deployments/web/scale",
            "deployments.apps \"web\" is forbidden: User \"alice\" cannot update resource \
             \"deployments/scale\" in API group \"apps\" in the namespace \"demo\"",
        ),
        (
            "GET",
            "/apis",
            "forbidden: User \"alice\" cannot get path \"/apis\"",
        ),
    ] {
        let answer = cluster.sends(Some(&alice()), method, path, &Value::Null);
        assert_eq!(answer, (403, expected.into()));
    }
}

/// Whether there is such an object is not for somebody who may not read it.
#[test]
fn a_refusal_does_not_say_whether_there_is_such_an_object() {
    let cluster = Cluster::new();
    let object = ConfigMap {
        api_version: "v1".into(),
        kind: "ConfigMap".into(),
        metadata: ObjectMeta::new("there", "demo"),
        data: HashMap::new(),
    };
    cluster.put(Resource::ConfigMap(object.clone()));
    for method in ["GET", "DELETE", "PUT"] {
        let [there, missing] = ["there", "other"].map(|name| {
            let path = format!("/api/v1/namespaces/demo/configmaps/{name}");
            let (code, message) = cluster.sends(Some(&alice()), method, &path, &Value::Null);
            (code, message.replace(name, "<name>"))
        });
        assert_eq!(there.0, 403);
        assert_eq!(there, missing);
    }
    let configmaps = "/api/v1/namespaces/demo/configmaps";
    let created = cluster.sends(Some(&alice()), "POST", configmaps, &body(object));
    assert_eq!(created.0, 403);
}

#[test]
fn a_rule_that_is_added_or_removed_counts_for_the_next_request() {
    let cluster = Cluster::new();
    let pods = "/api/v1/namespaces/demo/pods";
    let may = || cluster.asks(Some(&alice()), "GET", pods) == 200;
    assert!(!may());
    let read = vec![rule("", &["pods"], &["get", "list"])];
    cluster.put(Resource::Role(role("reader", "demo", read.clone())));
    assert!(!may(), "a role that is not bound");
    let to = role_ref("Role", "reader");
    let bound = binding("alice", "demo", to, user("alice"));
    cluster.put(Resource::RoleBinding(bound.clone()));
    assert!(may());

    cluster.store.delete("Role", "demo", "reader").unwrap();
    assert!(!may(), "a binding to a role that is gone");
    cluster.put(Resource::Role(role("reader", "demo", read)));
    assert!(may());
    let without = role("reader", "demo", vec![]);
    cluster.store.update(Resource::Role(without)).unwrap();
    assert!(!may(), "a role that has lost its rules");
    let list = vec![rule("", &["pods"], &["list"])];
    let again = role("reader", "demo", list);
    cluster.store.update(Resource::Role(again)).unwrap();
    assert!(may());

    let for_bob = RoleBinding {
        subjects: vec![user("bob")],
        ..bound
    };
    cluster
        .store
        .update(Resource::RoleBinding(for_bob))
        .unwrap();
    assert!(!may(), "a binding that names somebody else now");
    assert_eq!(cluster.asks(Some(&someone("bob", &[])), "GET", pods), 200);
    cluster
        .store
        .delete("RoleBinding", "demo", "alice")
        .unwrap();
    assert_eq!(cluster.asks(Some(&someone("bob", &[])), "GET", pods), 403);
}

#[test]
fn what_is_bound_in_a_namespace_is_for_that_one() {
    let read = vec![rule("", &["pods", "nodes", "namespaces"], &["get", "list"])];
    let cluster = Cluster::where_alice_has(read.clone(), "demo");
    for (path, code) in [
        ("/api/v1/namespaces/demo/pods", 200),
        ("/api/v1/namespaces/demo/pods/web", 200),
        ("/api/v1/namespaces/demo", 200),
        ("/api/v1/namespaces/other/pods", 403),
        ("/api/v1/namespaces/other", 403),
        ("/api/v1/namespaces/Demo/pods", 403),
        ("/api/v1/namespaces/demo%2f/pods", 403),
        ("/api/v1/pods", 403),
        ("/api/v1/nodes", 403),
        ("/api/v1/namespaces", 403),
    ] {
        assert_eq!(cluster.asks(Some(&alice()), "GET", path), code, "{path}");
    }
    let cluster = Cluster::where_alice_has(read, "");
    for path in [
        "/api/v1/namespaces/demo/pods",
        "/api/v1/namespaces/other/pods/web",
        "/api/v1/pods",
        "/api/v1/nodes/n1",
        "/api/v1/namespaces",
    ] {
        assert_eq!(cluster.asks(Some(&alice()), "GET", path), 200, "{path}");
        assert_eq!(cluster.asks(Some(&alice()), "DELETE", path), 403, "{path}");
    }
}

#[test]
fn a_group_and_everybody_who_is_known_can_be_bound() {
    for (subject, who, code) in [
        (group("developers"), alice(), 200),
        (group("developers"), someone("bob", &["operators"]), 403),
        // A user is no group, and the other way round.
        (user("developers"), alice(), 403),
        (group("alice"), alice(), 403),
        // Kubernetes puts everybody whom it knows into this one.
        (group("system:authenticated"), alice(), 200),
        (group("system:authenticated"), someone("bob", &[]), 200),
        // A kind or a group of kinds that is something else.
        (
            Subject {
                kind: "user".into(),
                ..user("alice")
            },
            alice(),
            403,
        ),
        (
            Subject {
                api_group: Some("example.com".into()),
                ..user("alice")
            },
            alice(),
            403,
        ),
        (
            Subject {
                api_group: None,
                ..user("alice")
            },
            alice(),
            200,
        ),
        (
            Subject {
                kind: "ServiceAccount".into(),
                name: "robot".into(),
                namespace: Some("demo".into()),
                api_group: None,
            },
            someone("system:serviceaccount:demo:robot", &[]),
            200,
        ),
    ] {
        let cluster = Cluster::new();
        let read = vec![rule("", &["nodes"], &["list"])];
        cluster.put(Resource::ClusterRole(cluster_role("reader", read)));
        let to = role_ref("ClusterRole", "reader");
        let bound = cluster_binding("bound", to, subject.clone());
        cluster.put(Resource::ClusterRoleBinding(bound));
        let answer = cluster.asks(Some(&who), "GET", "/api/v1/nodes");
        assert_eq!(answer, code, "{subject:?} for {who:?}");
    }
}

/// Only what somebody can read and delete again under its name gives rights.
#[test]
fn an_object_that_is_not_what_it_should_be_gives_nothing() {
    let all = || cluster_role("all", everything());
    let to_all = || role_ref("ClusterRole", "all");
    let bound = |to: RoleRef| cluster_binding("alice", to, user("alice"));
    let inside = |mut object: Resource| {
        object.metadata_mut().namespace = "demo".into();
        object
    };
    let given = vec![
        Resource::ClusterRole(all()),
        Resource::ClusterRoleBinding(bound(to_all())),
    ];
    let nothing: Vec<(&str, Vec<Resource>)> = vec![
        (
            "a ClusterRole in a namespace",
            vec![
                inside(Resource::ClusterRole(all())),
                Resource::ClusterRoleBinding(bound(to_all())),
            ],
        ),
        (
            "a ClusterRoleBinding in a namespace",
            vec![
                Resource::ClusterRole(all()),
                inside(Resource::ClusterRoleBinding(bound(to_all()))),
            ],
        ),
        (
            "a RoleBinding in none",
            vec![
                Resource::ClusterRole(all()),
                Resource::RoleBinding(binding("alice", "", to_all(), user("alice"))),
            ],
        ),
        (
            "a binding for the cluster to a Role",
            vec![
                Resource::Role(role("all", "", everything())),
                Resource::ClusterRoleBinding(bound(role_ref("Role", "all"))),
            ],
        ),
        (
            "a role of another API group",
            vec![
                Resource::ClusterRole(all()),
                Resource::ClusterRoleBinding(bound(RoleRef {
                    api_group: "example.com".into(),
                    ..to_all()
                })),
            ],
        ),
        (
            "a kind of role that there is not",
            vec![
                Resource::ClusterRole(all()),
                Resource::ClusterRoleBinding(bound(role_ref("clusterrole", "all"))),
            ],
        ),
    ];
    let answer = |objects: Vec<Resource>| {
        let cluster = Cluster::new();
        for object in objects {
            cluster.put(object);
        }
        cluster.asks(Some(&alice()), "GET", "/api/v1/namespaces/demo/pods")
    };
    assert_eq!(answer(given), 200);
    for (name, objects) in nothing {
        assert_eq!(answer(objects), 403, "{name}");
    }
}

#[test]
fn who_may_ask_every_path_is_told_that_there_is_none() {
    let cluster = Cluster::where_alice_has(everything(), "");
    for path in [
        "/nowhere",
        "/api/v1/gadgets",
        "/apis/example.com/v1/gadgets",
        "/healthz/",
    ] {
        let answer = cluster.sends(Some(&alice()), "GET", path, &Value::Null);
        let message = "the server could not find the requested resource";
        assert_eq!(answer, (404, message.into()), "{path}");
        assert_eq!(cluster.asks(Some(&someone("bob", &[])), "GET", path), 403);
    }
}

// ── Those that are more than a name ──────────────────────────────────────────

#[test]
fn the_masters_may_do_everything_without_a_rule() {
    let cluster = Cluster::new();
    let master = someone("anybody", &["others", "system:masters"]);
    let router = cave_apiserver::router(cluster.store.clone());
    for (path, methods) in routes_of(&router) {
        for method in methods {
            let answer = cluster.asks(Some(&master), method.as_str(), &filled_in(&path));
            assert_eq!(answer, 200, "{method} {path}");
        }
    }
    let role = cluster_role("all", everything());
    let roles = format!("/apis/{RBAC}/v1/clusterroles");
    let answer = cluster.sends(Some(&master), "POST", &roles, &body(role));
    assert_eq!(answer.0, 200);
    for who in [
        someone("system:masters", &[]),
        someone("anybody", &["system:masters "]),
        someone("anybody", &["System:Masters"]),
    ] {
        assert_eq!(cluster.asks(Some(&who), "GET", "/api/v1/nodes"), 403);
    }
}

#[test]
fn a_node_reads_and_writes_its_own_object_and_nothing_else() {
    let cluster = Cluster::new();
    let own = someone("system:node:n1", &["system:nodes"]);
    let asks = |method, path| cluster.asks(Some(&own), method, path);
    for (method, path, code) in [
        ("GET", "/api/v1/nodes/n1", 200),
        ("HEAD", "/api/v1/nodes/n1", 200),
        ("PUT", "/api/v1/nodes/n1", 200),
        ("PATCH", "/api/v1/nodes/n1", 200),
        // What an operator has noted on it would be gone with it.
        ("DELETE", "/api/v1/nodes/n1", 403),
        ("GET", "/api/v1/nodes/n2", 403),
        ("GET", "/api/v1/nodes/N1", 403),
        ("GET", "/api/v1/nodes/n1%20", 403),
        ("PUT", "/api/v1/nodes/n2", 403),
        ("PUT", "/api/v1/nodes/n1/status", 200),
        ("PATCH", "/api/v1/nodes/n1/status", 200),
        ("PATCH", "/api/v1/nodes/n2/status", 403),
        ("DELETE", "/api/v1/nodes/n2", 403),
        ("GET", "/api/v1/nodes", 403),
        ("GET", "/api/v1/nodes?fieldSelector=metadata.name%3Dn1", 403),
        ("DELETE", "/api/v1/nodes", 403),
        ("GET", "/api/v1/pods", 403),
        ("GET", "/api/v1/namespaces/n1", 403),
        ("GET", "/api/v1/namespaces/default/secrets", 403),
        ("GET", "/api", 403),
        ("GET", "/api/v1/certificatesigningrequests/csr-n1", 403),
        ("POST", "/raft/rpc", 403),
        ("POST", "/api/v1/cluster/propose", 403),
    ] {
        assert_eq!(asks(method, path), code, "{method} {path}");
    }
    // The name of a new object is in the body.
    let nodes = "/api/v1/nodes";
    let creates = |object| cluster.sends(Some(&own), "POST", nodes, &object);
    assert_eq!(creates(body(node("n1", ""))).0, 200);
    let (code, message) = creates(body(node("n2", "")));
    assert_eq!(code, 403);
    assert!(message.contains("\"system:node:n1\""), "{message}");
    assert!(message.contains("\"n2\""), "{message}");
    assert_eq!(creates(body(node("n1", "demo"))).0, 403);
    // The kind and the version are in the path (`defaultGVK` in
    // apiserver/pkg/endpoints/handlers/create.go).
    assert_eq!(creates(json!({"metadata": {"name": "n1"}})).0, 200);
    assert_eq!(creates(json!({"metadata": {}})).0, 403);
    // It cannot give itself every label.
    let labelled =
        |label: &str| creates(json!({"metadata": {"name": "n1", "labels": {label: "a"}}}));
    assert_eq!(labelled("kubernetes.io/hostname").0, 200);
    let (code, message) = labelled("node-restriction.kubernetes.io/a");
    assert_eq!(code, 403);
    assert!(
        message.contains("node-restriction.kubernetes.io/a"),
        "{message}"
    );
    assert_eq!(creates(Value::Null).0, 422);
}

/// An update that makes an object takes the right to create it, which a node
/// has for the objects with its name.
#[test]
fn a_node_makes_its_own_objects_with_an_update_too() {
    let cluster = Cluster::new();
    let own = someone("system:node:n1", &["system:nodes"]);
    let leases = "/apis/coordination.k8s.io/v1/namespaces/kube-node-lease/leases";
    for (path, may) in [
        (format!("{leases}/n1"), true),
        (format!("{leases}/n2"), false),
        ("/api/v1/nodes/n1".into(), true),
        ("/api/v1/nodes/n2".into(), false),
        ("/api/v1/nodes/n1/status".into(), false),
        ("/apis/storage.k8s.io/v1/csinodes/n1".into(), true),
        ("/apis/storage.k8s.io/v1/csinodes/n2".into(), false),
        ("/api/v1/namespaces/default/events/started".into(), true),
        ("/api/v1/namespaces/default/pods/n1".into(), false),
        ("/api/v1/namespaces/default/services/n1".into(), false),
    ] {
        for method in [Method::PUT, Method::PATCH] {
            let refused = cluster.access.no_create(&own, &method, &uri(&path));
            assert_eq!(refused.is_none(), may, "{method} {path}");
        }
    }
}

/// `plugin/pkg/auth/authorizer/node/node_authorizer.go`, and for what is in a
/// body `plugin/pkg/admission/noderestriction/admission.go`.
#[test]
fn a_node_sees_to_the_pods_that_it_has() {
    let cluster = Cluster::new();
    let pod = |name: &str, node: &str, secret: &str| {
        json!({"apiVersion": "v1", "kind": "Pod", "metadata": {"name": name, "namespace": "demo"}, "spec": {
            "nodeName": node, "serviceAccountName": format!("of-{name}"),
            "imagePullSecrets": [{"name": format!("{secret}-pull")}],
            "containers": [{"name": "c", "image": "a",
                "env": [{"name": "A", "valueFrom": {"secretKeyRef": {"name": format!("{secret}-env"), "key": "k"}}}],
                "envFrom": [{"configMapRef": {"name": format!("{secret}-from")}}]}],
            "volumes": [
                {"name": "a", "secret": {"secretName": secret}},
                {"name": "b", "projected": {"sources": [{"configMap": {"name": format!("{secret}-map")}}]}},
                {"name": "c", "persistentVolumeClaim": {"claimName": format!("{secret}-claim")}}]}})
    };
    let put = |object: Value| cluster.put(serde_json::from_value(object).unwrap());
    put(pod("mine", "n1", "s1"));
    put(pod("other", "n2", "s2"));
    put(pod("new", "", "s3"));
    for (claim, volume) in [("s1-claim", "pv1"), ("s2-claim", "pv2")] {
        put(json!({"apiVersion": "v1", "kind": "PersistentVolumeClaim",
            "metadata": {"name": claim, "namespace": "demo"}, "spec": {"volumeName": volume}}));
    }
    let own = someone("system:node:n1", &["system:nodes"]);
    let demo = "/api/v1/namespaces/demo";
    let leases = "/apis/coordination.k8s.io/v1/namespaces";
    let csi = "/apis/storage.k8s.io/v1/csinodes";
    for (method, path, code) in [
        ("GET", format!("{demo}/pods/mine"), 200),
        ("PATCH", format!("{demo}/pods/mine/status"), 200),
        ("PUT", format!("{demo}/pods/mine/status"), 200),
        ("DELETE", format!("{demo}/pods/mine"), 200),
        ("POST", format!("{demo}/pods/mine/eviction"), 200),
        ("PATCH", format!("{demo}/pods/mine"), 403),
        ("POST", format!("{demo}/pods/mine/binding"), 403),
        ("GET", format!("{demo}/pods/other"), 403),
        ("PATCH", format!("{demo}/pods/other/status"), 403),
        ("PATCH", format!("{demo}/pods/new/status"), 403),
        ("PATCH", format!("{demo}/pods/none/status"), 403),
        ("DELETE", format!("{demo}/pods/other"), 403),
        ("POST", format!("{demo}/pods"), 403),
        ("DELETE", format!("{demo}/pods"), 403),
        // Lists of what it has, and of nothing else.
        (
            "GET",
            "/api/v1/pods?fieldSelector=spec.nodeName%3Dn1".into(),
            200,
        ),
        (
            "GET",
            "/api/v1/pods?watch=true&fieldSelector=spec.nodeName=n1,status.phase!=Failed".into(),
            200,
        ),
        (
            "GET",
            "/api/v1/pods?fieldSelector=spec.nodeName%3Dn2".into(),
            403,
        ),
        (
            "GET",
            "/api/v1/pods?fieldSelector=spec.nodeName!%3Dn1".into(),
            403,
        ),
        ("GET", "/api/v1/pods".into(), 403),
        (
            "GET",
            format!("{demo}/pods/other?watch=true&fieldSelector=spec.nodeName%3Dn1"),
            403,
        ),
        // What its pods name.
        ("GET", format!("{demo}/secrets/s1"), 200),
        ("GET", format!("{demo}/secrets/s1-env"), 200),
        ("GET", format!("{demo}/secrets/s1-pull"), 200),
        (
            "GET",
            format!("{demo}/secrets?watch=1&fieldSelector=metadata.name%3Ds1"),
            200,
        ),
        ("GET", format!("{demo}/configmaps/s1-from"), 200),
        ("GET", format!("{demo}/configmaps/s1-map"), 200),
        (
            "GET",
            format!("{demo}/persistentvolumeclaims/s1-claim"),
            200,
        ),
        ("GET", "/api/v1/persistentvolumes/pv1".into(), 200),
        ("GET", format!("{demo}/serviceaccounts/of-mine"), 200),
        ("GET", format!("{demo}/secrets/s2"), 403),
        ("GET", format!("{demo}/secrets/s3"), 403),
        ("GET", format!("{demo}/secrets/s1-map"), 403),
        ("GET", "/api/v1/namespaces/default/secrets/s1".into(), 403),
        ("GET", format!("{demo}/secrets"), 403),
        (
            "GET",
            format!("{demo}/secrets?fieldSelector=metadata.name!%3Ds1"),
            403,
        ),
        ("PUT", format!("{demo}/secrets/s1"), 403),
        ("GET", format!("{demo}/configmaps/s2-map"), 403),
        ("GET", "/api/v1/persistentvolumes/pv2".into(), 403),
        ("GET", format!("{demo}/serviceaccounts/of-other"), 403),
        // Its lease and its drivers.
        ("GET", format!("{leases}/kube-node-lease/leases/n1"), 200),
        ("PUT", format!("{leases}/kube-node-lease/leases/n1"), 200),
        ("PUT", format!("{leases}/kube-node-lease/leases/n2"), 403),
        ("GET", format!("{leases}/kube-node-lease/leases"), 403),
        ("PUT", format!("{leases}/kube-system/leases/n1"), 403),
        ("PATCH", format!("{csi}/n1"), 200),
        ("PATCH", format!("{csi}/n2"), 403),
        // What every node needs to know, and what it tells.
        ("GET", "/api/v1/services?watch=true".into(), 200),
        ("PUT", format!("{demo}/services/web"), 403),
        ("POST", format!("{demo}/events"), 200),
        ("GET", format!("{demo}/events"), 403),
        ("GET", "/api/v1/namespaces".into(), 403),
        (
            "GET",
            "/apis/rbac.authorization.k8s.io/v1/clusterroles".into(),
            403,
        ),
    ] {
        assert_eq!(
            cluster.asks(Some(&own), method, &path),
            code,
            "{method} {path}"
        );
    }
    // The name of a new object is in the body.
    let lease = |name: &str| json!({"metadata": {"name": name}});
    for path in [format!("{leases}/kube-node-lease/leases"), csi.to_string()] {
        let sends = |name| cluster.sends(Some(&own), "POST", &path, &lease(name)).0;
        assert_eq!((sends("n1"), sends("n2")), (200, 403), "{path}");
    }
    let elsewhere = format!("{leases}/default/leases");
    assert_eq!(
        cluster
            .sends(Some(&own), "POST", &elsewhere, &lease("n1"))
            .0,
        403
    );
}

/// The roles are those of `plugin/pkg/auth/authorizer/rbac/bootstrappolicy`,
/// and `schema/default_roles.py` has read them from a kube-apiserver.
#[test]
fn the_programs_of_a_cluster_have_their_roles() {
    let cluster = Cluster::new();
    let scheduler = someone("system:kube-scheduler", &[]);
    let binding = "/api/v1/namespaces/demo/pods/p/binding";
    assert_eq!(cluster.asks(Some(&scheduler), "POST", binding), 403);
    cave_apiserver::default_roles::create(&cluster.store);

    let account = |name: &str| someone(&format!("system:serviceaccount:kube-system:{name}"), &[]);
    let manager = someone("system:kube-controller-manager", &[]);
    let proxy = someone("system:kube-proxy", &[]);
    let (apps, core) = ("/apis/apps/v1/namespaces/demo", "/api/v1/namespaces/demo");
    let leases = "/apis/coordination.k8s.io/v1/namespaces/kube-system/leases";
    for (who, method, path, code) in [
        (&scheduler, "POST", binding.to_string(), 200),
        (&scheduler, "GET", "/api/v1/pods?watch=true".into(), 200),
        (&scheduler, "PUT", format!("{leases}/kube-scheduler"), 200),
        // For its own lock Kubernetes gives it all leases of this namespace.
        (&scheduler, "PUT", format!("{leases}/another"), 200),
        (
            &scheduler,
            "PUT",
            "/apis/coordination.k8s.io/v1/namespaces/default/leases/another".into(),
            403,
        ),
        (
            &scheduler,
            "PATCH",
            format!("{core}/persistentvolumeclaims/c"),
            200,
        ),
        (&scheduler, "POST", format!("{core}/pods"), 403),
        (&scheduler, "GET", format!("{core}/secrets/s"), 403),
        (
            &manager,
            "PUT",
            format!("{leases}/kube-controller-manager"),
            200,
        ),
        (&manager, "GET", format!("{apps}/deployments?watch=1"), 200),
        (&manager, "DELETE", format!("{core}/pods/p"), 403),
        (
            &account("replicaset-controller"),
            "POST",
            format!("{core}/pods"),
            200,
        ),
        (
            &account("replicaset-controller"),
            "PUT",
            format!("{apps}/replicasets/r/status"),
            200,
        ),
        (
            &account("replicaset-controller"),
            "PUT",
            format!("{apps}/deployments/d/status"),
            403,
        ),
        (
            &account("deployment-controller"),
            "POST",
            format!("{apps}/replicasets"),
            200,
        ),
        (
            &account("deployment-controller"),
            "POST",
            format!("{core}/pods"),
            403,
        ),
        (
            &account("generic-garbage-collector"),
            "DELETE",
            format!("{core}/secrets/s"),
            200,
        ),
        (
            &account("namespace-controller"),
            "PUT",
            "/api/v1/namespaces/demo/finalize".into(),
            200,
        ),
        (
            &account("cronjob-controller"),
            "PUT",
            "/api/v1/namespaces/demo/finalize".into(),
            403,
        ),
        (&account("default"), "GET", format!("{core}/pods"), 403),
        (
            &proxy,
            "GET",
            "/apis/discovery.k8s.io/v1/endpointslices?watch=1".into(),
            200,
        ),
        (&proxy, "GET", format!("{core}/secrets/s"), 403),
        // Everybody who is known may ask what there is.
        (&alice(), "GET", "/apis".into(), 200),
        (&alice(), "GET", "/openapi/v3/apis/apps/v1".into(), 200),
        (&alice(), "GET", "/api/v1/nodes".into(), 403),
        // The role of the nodes is there, and nobody has it: a rule cannot say
        // which pods are those of a node.
        (
            &someone("system:node:n1", &["system:nodes"]),
            "GET",
            format!("{core}/secrets/s"),
            403,
        ),
    ] {
        assert_eq!(
            cluster.asks(Some(who), method, &path),
            code,
            "{} {method} {path}",
            who.user
        );
    }

    // Every binding leads to a role, and a second time nothing is new.
    let count = |kind: &str| cluster.store.list(kind, "").len();
    let before = cluster.store.version();
    assert_eq!(
        (count("ClusterRole"), count("ClusterRoleBinding")),
        (45, 45)
    );
    cave_apiserver::default_roles::create(&cluster.store);
    assert_eq!(cluster.store.version(), before);
    for binding in cluster.store.list("ClusterRoleBinding", "") {
        let role = serde_json::to_value(&binding).unwrap()["roleRef"]["name"].clone();
        cluster
            .store
            .get("ClusterRole", "", role.as_str().unwrap())
            .unwrap();
    }
}

/// Name and group belong together (`NodeIdentity` in
/// `pkg/auth/nodeidentifier/default.go`).
#[test]
fn a_node_has_the_name_and_the_group_of_one() {
    let cluster = Cluster::new();
    for who in [
        someone("system:node:n1", &[]),
        someone("system:node:n1", &["system:node"]),
        someone("n1", &["system:nodes"]),
        someone("system:nodes:n1", &["system:nodes"]),
        someone("system:node:", &["system:nodes"]),
    ] {
        assert_eq!(who.node_name(), None, "{who:?}");
        let answer = cluster.asks(Some(&who), "GET", "/api/v1/nodes/n1");
        assert_eq!(answer, 403, "{who:?}");
    }
    let node = someone("system:node:n1", &["system:nodes"]);
    assert_eq!(node.node_name(), Some("n1"));
}

const BETWEEN_NODES: &[&str] = &["/raft/rpc", "/raft/message", "/api/v1/cluster/propose"];

/// No rule gives these, and no other group: only the certificate of a node of
/// the control plane says which one it is.
#[test]
fn what_the_nodes_of_the_control_plane_tell_each_other_is_theirs() {
    let cluster = Cluster::where_alice_has(everything(), "");
    let peer = someone("system:cave-peer:2", &["system:cave-peers"]);
    for path in BETWEEN_NODES {
        assert_eq!(cluster.asks(Some(&peer), "POST", path), 200, "{path}");
        for who in [
            alice(),
            someone("anybody", &["system:masters"]),
            someone("system:node:n1", &["system:nodes"]),
            someone("system:cave-peer:2", &[]),
            someone("alice", &["system:cave-peers"]),
            someone("system:cave-peer:", &["system:cave-peers"]),
        ] {
            let answer = cluster.sends(Some(&who), "POST", path, &Value::Null);
            let message = format!("forbidden: User {:?} cannot post path {path:?}", who.user);
            assert_eq!(answer, (403, message), "{who:?}");
        }
        assert_eq!(cluster.asks(None, "POST", path), 401, "{path}");
        assert_eq!(cluster.asks(Some(&peer), "GET", path), 403, "{path}");
    }
    // And they have nothing else.
    for path in ["/api/v1/nodes", "/api/v1/cluster/members", "/api"] {
        assert_eq!(cluster.asks(Some(&peer), "GET", path), 403, "{path}");
    }
}

#[test]
fn the_number_of_a_node_is_written_in_one_way() {
    let number = |user: &str| someone(user, &["system:cave-peers"]).peer_number();
    assert_eq!(number("system:cave-peer:2"), Some(2));
    assert_eq!(
        number(&format!("system:cave-peer:{}", u64::MAX)),
        Some(u64::MAX)
    );
    for user in [
        "system:cave-peer:",
        "system:cave-peer:02",
        "system:cave-peer:+2",
        "system:cave-peer:-2",
        "system:cave-peer: 2",
        "system:cave-peer:2 ",
        "system:cave-peer:two",
        "system:cave-peer:18446744073709551616",
        "system:cave-peer:2:3",
        "system:node:2",
        "2",
    ] {
        assert_eq!(number(user), None, "{user}");
    }
    let without_the_group = someone("system:cave-peer:2", &["system:nodes"]);
    assert_eq!(without_the_group.peer_number(), None);
}

#[test]
fn to_have_everything_takes_every_resource_and_every_path() {
    let may = |rules, namespace| {
        let cluster = Cluster::where_alice_has(rules, namespace);
        cluster.access.may_do_everything(&alice())
    };
    assert!(may(everything(), ""));
    assert!(!may(everything(), "demo"));
    assert!(!may(vec![rule("*", &["*"], &["*"])], ""));
    assert!(!may(vec![paths(&["*"], &["*"])], ""));
    let access = Cluster::new().access;
    assert!(access.may_do_everything(&someone("anybody", &["system:masters"])));
    assert!(!access.may_do_everything(&alice()));
}

// ── Nobody gives away more than they have ────────────────────────────────────

fn clusterroles() -> String {
    format!("/apis/{RBAC}/v1/clusterroles")
}
fn clusterrolebindings() -> String {
    format!("/apis/{RBAC}/v1/clusterrolebindings")
}
fn roles(namespace: &str) -> String {
    format!("/apis/{RBAC}/v1/namespaces/{namespace}/roles")
}
fn rolebindings(namespace: &str) -> String {
    format!("/apis/{RBAC}/v1/namespaces/{namespace}/rolebindings")
}

/// May write every role and binding, and reads pods.
fn keeper_of_roles() -> Vec<PolicyRule> {
    vec![
        rule(
            RBAC,
            &["*"],
            &["get", "create", "update", "patch", "delete"],
        ),
        rule("", &["pods"], &["get", "list"]),
        paths(&["/api", "/api/*"], &["get"]),
    ]
}

/// Whoever writes a role has all that is in it already, where the role counts,
/// or may `escalate` it (`registry/rbac/clusterrole/policybased/storage.go`).
#[test]
fn a_role_has_no_more_in_it_than_its_writer_has() {
    let less = || vec![rule("", &["pods"], &["get"])];
    let more = || vec![rule("", &["pods", "secrets"], &["get"])];

    let cluster = Cluster::where_alice_has(keeper_of_roles(), "");
    let creates =
        |path: String, object: Value| cluster.sends(Some(&alice()), "POST", &path, &object);
    for (rules, code) in [
        (less(), 200),
        (vec![], 200),
        (vec![paths(&["/api/v1"], &["get"])], 200),
        (more(), 403),
        (vec![rule("", &["pods"], &["*"])], 403),
        (vec![paths(&["/*"], &["get"])], 403),
        (everything(), 403),
    ] {
        let answer = creates(clusterroles(), body(cluster_role("new", rules.clone())));
        assert_eq!(answer.0, code, "{rules:?}: {}", answer.1);
        // Where the object says it belongs counts for nothing: the path does.
        let answer = creates(roles("demo"), body(role("new", "other", rules.clone())));
        assert_eq!(answer.0, code, "{rules:?}: {}", answer.1);
    }
    let (_, message) = creates(clusterroles(), body(cluster_role("new", more())));
    for part in ["\"alice\"", "clusterroles", "\"new\"", "secrets"] {
        assert!(message.contains(part), "{part} in {message}");
    }
    let path = format!("{}/new", clusterroles());
    let put = cluster.sends(
        Some(&alice()),
        "PUT",
        &path,
        &body(cluster_role("new", more())),
    );
    assert_eq!(put.0, 403);
    // A part of an object does not say what the whole one is after it.
    assert_eq!(cluster.asks(Some(&alice()), "PATCH", &path), 403);
    let with_everything = Cluster::where_alice_has(everything(), "");
    assert_eq!(with_everything.asks(Some(&alice()), "PATCH", &path), 200);

    // In a namespace: what alice has there is not for the cluster.
    let cluster = Cluster::where_alice_has(keeper_of_roles(), "demo");
    for (path, object, code) in [
        (roles("demo"), body(role("new", "demo", less())), 200),
        (roles("demo"), body(role("new", "demo", more())), 403),
        (roles("other"), body(role("new", "other", less())), 403),
        (clusterroles(), body(cluster_role("new", less())), 403),
    ] {
        let answer = cluster.sends(Some(&alice()), "POST", &path, &object);
        assert_eq!(answer.0, code, "{path}: {}", answer.1);
    }

    // With the verb for it, everything.
    let mut rules = keeper_of_roles();
    rules.push(rule(RBAC, &["clusterroles"], &["escalate"]));
    let cluster = Cluster::where_alice_has(rules, "");
    for (path, object, code) in [
        (clusterroles(), body(cluster_role("new", more())), 200),
        (roles("demo"), body(role("new", "demo", more())), 403),
    ] {
        let answer = cluster.sends(Some(&alice()), "POST", &path, &object);
        assert_eq!(answer.0, code, "{path}: {}", answer.1);
    }
}

/// A role that gathers the rules of others can have anything in it later.
#[test]
fn a_role_that_gathers_others_is_for_who_has_everything() {
    let gathering = || {
        body(ClusterRole {
            aggregation_rule: Some(AggregationRule::default()),
            ..cluster_role("new", vec![])
        })
    };
    let cluster = Cluster::where_alice_has(keeper_of_roles(), "");
    let answer = cluster.sends(Some(&alice()), "POST", &clusterroles(), &gathering());
    assert_eq!(answer.0, 403);
    let cluster = Cluster::where_alice_has(everything(), "");
    let answer = cluster.sends(Some(&alice()), "POST", &clusterroles(), &gathering());
    assert_eq!(answer.0, 200);
}

/// Whoever writes a binding has all that is in the role it names already, where
/// the binding counts, or may `bind` that role
/// (`registry/rbac/clusterrolebinding/policybased/storage.go`).
#[test]
fn a_binding_gives_no_more_than_its_writer_has() {
    let prepared = |rules: Vec<PolicyRule>, namespace: &str| {
        let cluster = Cluster::where_alice_has(rules, namespace);
        let less = vec![rule("", &["pods"], &["get"])];
        let more = vec![rule("", &["secrets"], &["get"])];
        cluster.put(Resource::ClusterRole(cluster_role("less", less.clone())));
        cluster.put(Resource::ClusterRole(cluster_role("more", more.clone())));
        cluster.put(Resource::Role(role("less", "demo", less)));
        cluster.put(Resource::Role(role("more", "demo", more)));
        cluster
    };
    let for_cluster = |name: &str| {
        let to = role_ref("ClusterRole", name);
        body(cluster_binding("new", to, user("bob")))
    };
    let inside = |kind: &str, name: &str| {
        let to = role_ref(kind, name);
        body(binding("new", "other", to, user("bob")))
    };
    let expect = |cluster: &Cluster, path: String, object: Value, code: u16| {
        let answer = cluster.sends(Some(&alice()), "POST", &path, &object);
        assert_eq!(
            answer.0, code,
            "{path} {}: {}",
            object["role_ref"], answer.1
        );
        answer.1
    };

    let cluster = prepared(keeper_of_roles(), "");
    expect(&cluster, clusterrolebindings(), for_cluster("less"), 200);
    let more = expect(&cluster, clusterrolebindings(), for_cluster("more"), 403);
    let missing = expect(&cluster, clusterrolebindings(), for_cluster("none"), 403);
    // Nor does it say what is in a role, or that there is one.
    assert_eq!(more.replace("more", "none"), missing);
    assert!(!more.contains("secrets"), "{more}");
    for kind in ["Role", "ClusterRole"] {
        expect(&cluster, rolebindings("demo"), inside(kind, "less"), 200);
        expect(&cluster, rolebindings("demo"), inside(kind, "more"), 403);
        expect(&cluster, rolebindings("demo"), inside(kind, "none"), 403);
    }
    // A role is one of the namespace in the path, whatever the object says.
    expect(&cluster, rolebindings("other"), inside("Role", "less"), 403);

    let cluster = prepared(keeper_of_roles(), "demo");
    expect(
        &cluster,
        rolebindings("demo"),
        inside("ClusterRole", "less"),
        200,
    );
    expect(
        &cluster,
        rolebindings("demo"),
        inside("ClusterRole", "more"),
        403,
    );
    expect(&cluster, clusterrolebindings(), for_cluster("less"), 403);

    // With the verb for it, this role and no other.
    let mut rules = keeper_of_roles();
    rules.push(PolicyRule {
        resource_names: strings(&["more"]),
        ..rule(RBAC, &["clusterroles"], &["bind"])
    });
    let cluster = prepared(rules, "");
    expect(&cluster, clusterrolebindings(), for_cluster("more"), 200);
    expect(
        &cluster,
        rolebindings("demo"),
        inside("ClusterRole", "more"),
        200,
    );
    expect(&cluster, rolebindings("demo"), inside("Role", "more"), 403);
    expect(
        &cluster,
        clusterrolebindings(),
        for_cluster("of-alice"),
        200,
    );
    expect(&cluster, clusterrolebindings(), for_cluster("none"), 403);
}

/// They would be in the store and could never be read or deleted by name.
#[tokio::test]
async fn a_role_for_the_cluster_is_in_no_namespace() {
    let cluster = Cluster::where_alice_has(everything(), "");
    let mut role = cluster_role("new", vec![]);
    role.metadata.namespace = "demo".into();
    let mut bound = cluster_binding("new", role_ref("ClusterRole", "of-alice"), user("bob"));
    bound.metadata.namespace = "demo".into();
    for (path, object) in [
        (clusterroles(), body(role)),
        (clusterrolebindings(), body(bound)),
        (
            clusterrolebindings(),
            body(cluster_binding(
                "new",
                role_ref("Role", "of-alice"),
                user("bob"),
            )),
        ),
    ] {
        let answer = cluster.sends(Some(&alice()), "POST", &path, &object);
        assert_eq!(answer.0, 422, "{path}: {}", answer.1);
    }
    // One without a name is for the route, which says what is missing.
    let nameless = json!({"rules": []}).to_string();
    let request = Request::post(clusterroles())
        .header("content-type", "application/json")
        .body(axum::body::Body::from(nameless));
    let router = cave_apiserver::router(cluster.store.clone());
    let answer = router.oneshot(request.unwrap()).await.unwrap();
    assert_eq!(answer.status(), 422);
}

/// The names of the fields are those of the API. What the route does not know
/// it drops, and here it counts for nothing either.
#[tokio::test]
async fn a_body_has_the_same_meaning_here_and_in_the_route() {
    let mine = |name_field: &str| {
        let mut rule = json!({ "apiGroups": [""], "resources": ["secrets"], "verbs": ["get"] });
        rule[name_field] = json!(["mine"]);
        rule
    };
    let own: PolicyRule = serde_json::from_value(mine("resourceNames")).unwrap();
    let mut rules = keeper_of_roles();
    rules.push(own);
    let cluster = Cluster::where_alice_has(rules, "demo");
    let one = format!("{}/r", roles("demo"));
    let role = |rule: Value| json!({ "metadata": { "name": "r" }, "rules": [rule] });
    let alice = alice();
    let sends = |body: &Value| cluster.sends(Some(&alice), "PUT", &one, body).0;
    assert_eq!(sends(&role(mine("resourceNames"))), 200);
    assert_eq!(sends(&role(mine("resource_names"))), 403);
    assert_eq!(sends(&role(mine("ResourceNames"))), 403);

    // The same for the role a binding names: without a name there is none.
    let to = |field: &str| {
        let mut binding = json!({ "metadata": { "name": "b" } });
        binding[field] = json!({
            "apiGroup": RBAC, "kind": "ClusterRole", "name": "of-alice",
        });
        binding
    };
    let binds = |body: &Value| {
        cluster
            .sends(Some(&alice), "POST", &rolebindings("demo"), body)
            .0
    };
    assert_eq!(binds(&to("roleRef")), 200);
    assert_ne!(binds(&to("role_ref")), 200);
}

/// What is looked at in a body is what the route stores, for every body of
/// `kubernetes/recorded.json` that is taken.
#[tokio::test]
async fn a_body_is_read_like_the_route_reads_it() {
    use cave_apiserver::api::{body, kinds::by_kind};
    let steps: Vec<Value> = serde_json::from_str(include_str!("kubernetes/recorded.json")).unwrap();
    let router = cave_apiserver::router(cave_apiserver::new_state());
    let mut compared = 0;
    for step in steps.iter().filter(|step| step["method"] == "POST") {
        let (path, sent) = (step["path"].as_str().unwrap(), step["body"].to_string());
        let Some(kind) = step["body"]["kind"].as_str().and_then(by_kind) else {
            continue;
        };
        let request = Request::post(path)
            .header("content-type", "application/json")
            .body(axum::body::Body::from(sent.clone()));
        let answer = router.clone().oneshot(request.unwrap()).await.unwrap();
        if answer.status() != StatusCode::CREATED || !path.contains(kind.plural) {
            continue;
        }
        let stored = axum::body::to_bytes(answer.into_body(), usize::MAX).await;
        let stored: Value = serde_json::from_slice(&stored.unwrap()).unwrap();
        for form in ["", "application/json", "application/yaml"] {
            let object = body::object(form, sent.as_bytes(), kind).unwrap();
            for field in ["data", "rules", "roleRef", "subjects", "aggregationRule"] {
                // An empty list comes out of the store as null.
                let object = match &object[field] {
                    Value::Array(items) if items.is_empty() => &Value::Null,
                    other => other,
                };
                assert_eq!(object, &stored[field], "{} {form}", step["name"]);
            }
            // Of these the server fills in some more.
            if !matches!(kind.kind, "Service" | "Job" | "Pod" | "Namespace") {
                assert_eq!(object["spec"], stored["spec"], "{} {form}", step["name"]);
            }
        }
        compared += 1;
    }
    assert!(compared > 40, "{compared}");
}
