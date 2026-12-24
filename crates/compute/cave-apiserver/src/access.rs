// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Who may do what at the apiserver.
//!
//! [`Access::decide`] is the one place that says so, for every request: who
//! sends it, its method and its path are all it goes by. What it does not know
//! it refuses, so a route that is added to the router answers nobody until
//! there is a decision about it here; `tests/access.rs` walks the routes and
//! fails until then.
//!
//! | Path | nobody | a node, `system:nodes` | a peer, `system:cave-peers` | everybody else |
//! |---|---|---|---|---|
//! | the seven in [`OPEN`] | yes | yes | yes | yes |
//! | those in [`BETWEEN_PEERS`] | 401 | 403 | yes, with its own number | 403 |
//! | what [`node_access`] names | 401 | yes | a rule | a rule |
//! | another path in [`PATHS`] | 401 | a rule | a rule | a rule |
//! | a resource in [`RESOURCES`] | 401 | a rule | a rule | a rule |
//! | a path that is in none of them | 401 | 403, or 404 for who may ask every path | | |
//!
//! A rule is one of the roles that are stored in the apiserver and bound to
//! the user or to one of the groups, at the moment of the request. The group
//! `system:masters` needs none. A role or a binding is only written by somebody
//! who has what it gives.
//!
//! The words are those of Kubernetes: "Authorization", "Using RBAC
//! Authorization" and "Authenticating" in its documentation, and
//! kubernetes/kubernetes v1.36.0 (Apache-2.0), where the comments name a file.

use crate::api::{body, json, kinds};
pub use crate::node_access::NodeWriter;
use crate::node_access::{self, not_its_own_labels, May};
use crate::rbac::{
    not_covered, stored_binding, stored_role, NonResourceAttributes, PolicyRule, RbacAuthorizer,
    ResourceAttributes, SubjectAccessReview, SubjectAccessReviewSpec, API_GROUP as RBAC,
};
use crate::resources::Resource;
use crate::store::ResourceStore;
use axum::extract::Query;
use axum::http::{Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::Json;
use percent_encoding::percent_decode_str;
use serde_json::{json, Value};
use std::sync::Arc;

/// The group that may do everything, whatever the roles say.
pub const MASTERS: &str = "system:masters";
/// The group of the nodes, which are called `system:node:<name>`.
pub const NODES: &str = "system:nodes";
/// The group of the nodes of the control plane when they speak to each other,
/// as `system:cave-peer:<number>`.
pub const PEERS: &str = "system:cave-peers";
/// The group everybody is in who is known.
const AUTHENTICATED: &str = "system:authenticated";

const NODE: &str = "system:node:";
const PEER: &str = "system:cave-peer:";

// ── Who ──────────────────────────────────────────────────────────────────────

/// Who sends a request. Whoever makes one of these has checked it: a
/// certificate of the cluster's authority says it, or a token of the server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    pub user: String,
    pub groups: Vec<String>,
}

impl Identity {
    pub fn is_in(&self, group: &str) -> bool {
        self.groups.iter().any(|g| g == group)
    }

    /// The name of the node, if this is one.
    pub fn node_name(&self) -> Option<&str> {
        let name = self.user.strip_prefix(NODE)?;
        (self.is_in(NODES) && !name.is_empty()).then_some(name)
    }

    /// The number of the node of the control plane, if this is one.
    pub fn peer_number(&self) -> Option<u64> {
        let digits = self.user.strip_prefix(PEER)?;
        let number: u64 = digits.parse().ok()?;
        // `+2` and `02` are numbers, too, but not the name of node 2.
        (self.is_in(PEERS) && number.to_string() == digits).then_some(number)
    }
}

/// The user name of the node of the control plane with this number.
pub fn peer_user(number: u64) -> String {
    format!("{PEER}{number}")
}

// ── What ─────────────────────────────────────────────────────────────────────

/// What a request without a certificate or a token may do. No role adds to it.
/// The two `POST` bring a token for new nodes in their body.
const OPEN: &[(Method, &str)] = &[
    (Method::GET, "/healthz"),
    (Method::GET, "/livez"),
    (Method::GET, "/readyz"),
    (Method::GET, "/version"),
    (Method::GET, "/api/v1/bootstrap/ca"),
    (Method::POST, "/api/v1/bootstrap/join"),
    (Method::POST, "/api/v1/certificatesigningrequests"),
];

/// What the nodes of the control plane send each other. No role gives it, and
/// neither does `system:masters`: a message is from the node whose number is in
/// it, and only the certificate of that node has the number.
const BETWEEN_PEERS: &[(Method, &str)] = &[
    (Method::POST, "/raft/rpc"),
    (Method::POST, "/raft/message"),
    (Method::POST, "/api/v1/cluster/propose"),
];

/// The paths that are no resource.
const PATHS: &[&str] = &[
    "/healthz",
    "/livez",
    "/readyz",
    "/version",
    "/api",
    "/api/v1",
    "/apis",
    "/apis/apps",
    "/apis/apps/v1",
    "/apis/batch",
    "/apis/batch/v1",
    "/apis/networking.k8s.io",
    "/apis/networking.k8s.io/v1",
    "/apis/rbac.authorization.k8s.io",
    "/apis/rbac.authorization.k8s.io/v1",
    "/apis/storage.k8s.io",
    "/apis/storage.k8s.io/v1",
    "/apis/coordination.k8s.io",
    "/apis/coordination.k8s.io/v1",
    "/apis/discovery.k8s.io",
    "/apis/discovery.k8s.io/v1",
    "/apis/events.k8s.io",
    "/apis/events.k8s.io/v1",
    "/apis/policy",
    "/apis/policy/v1",
    "/openapi/v3",
    "/openapi/v3/api/v1",
    "/openapi/v3/apis/apps/v1",
    "/openapi/v3/apis/batch/v1",
    "/openapi/v3/apis/networking.k8s.io/v1",
    "/openapi/v3/apis/rbac.authorization.k8s.io/v1",
    "/openapi/v3/apis/storage.k8s.io/v1",
    "/openapi/v3/apis/coordination.k8s.io/v1",
    "/openapi/v3/apis/discovery.k8s.io/v1",
    "/openapi/v3/apis/events.k8s.io/v1",
    "/openapi/v3/apis/policy/v1",
    "/api/apiserver/health",
    "/api/apiserver/parity",
    // Of the ports of a cluster, in cave-runtime.
    "/api/v1/bootstrap/ca",
    "/api/v1/bootstrap/join",
    "/api/v1/cluster/leader",
    "/api/v1/cluster/members",
    "/api/v1/cluster/propose",
    "/raft/message",
    "/raft/rpc",
];

/// A kind of object and how a path names it.
struct ResourcePath {
    group: &'static str,
    version: &'static str,
    plural: &'static str,
    namespaced: bool,
    subresources: &'static [&'static str],
}

const fn in_namespaces(
    group: &'static str,
    plural: &'static str,
    subresources: &'static [&'static str],
) -> ResourcePath {
    ResourcePath {
        group,
        version: "v1",
        plural,
        namespaced: true,
        subresources,
    }
}

const fn of_the_cluster(
    group: &'static str,
    plural: &'static str,
    subresources: &'static [&'static str],
) -> ResourcePath {
    ResourcePath {
        group,
        version: "v1",
        plural,
        namespaced: false,
        subresources,
    }
}

const STATUS: &[&str] = &["status"];
const AND_SCALE: &[&str] = &["status", "scale"];

const RESOURCES: &[ResourcePath] = &[
    of_the_cluster("", "namespaces", &["status", "finalize"]),
    of_the_cluster("", "nodes", STATUS),
    of_the_cluster("", "persistentvolumes", STATUS),
    // This one is in cave-runtime, for the port of a cluster.
    of_the_cluster("", "certificatesigningrequests", &[]),
    in_namespaces("", "pods", &["status", "binding", "eviction"]),
    in_namespaces("", "services", STATUS),
    in_namespaces("", "configmaps", &[]),
    in_namespaces("", "secrets", &[]),
    in_namespaces("", "serviceaccounts", &[]),
    in_namespaces("", "events", &[]),
    in_namespaces("", "endpoints", &[]),
    in_namespaces("", "persistentvolumeclaims", STATUS),
    in_namespaces("", "resourcequotas", STATUS),
    in_namespaces("", "limitranges", &[]),
    in_namespaces("", "replicationcontrollers", AND_SCALE),
    in_namespaces("apps", "deployments", AND_SCALE),
    in_namespaces("apps", "statefulsets", AND_SCALE),
    in_namespaces("apps", "daemonsets", STATUS),
    in_namespaces("apps", "replicasets", AND_SCALE),
    in_namespaces("apps", "controllerrevisions", &[]),
    in_namespaces("batch", "jobs", STATUS),
    in_namespaces("batch", "cronjobs", STATUS),
    in_namespaces("networking.k8s.io", "ingresses", STATUS),
    in_namespaces("networking.k8s.io", "networkpolicies", &[]),
    of_the_cluster("storage.k8s.io", "storageclasses", &[]),
    of_the_cluster("storage.k8s.io", "csinodes", &[]),
    in_namespaces("coordination.k8s.io", "leases", &[]),
    in_namespaces("discovery.k8s.io", "endpointslices", &[]),
    in_namespaces("events.k8s.io", "events", &[]),
    in_namespaces("policy", "poddisruptionbudgets", STATUS),
    in_namespaces(RBAC, "roles", &[]),
    in_namespaces(RBAC, "rolebindings", &[]),
    of_the_cluster(RBAC, "clusterroles", &[]),
    of_the_cluster(RBAC, "clusterrolebindings", &[]),
];

/// What a request asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Asked {
    /// A path that is no resource, with the method in lower case as its verb.
    Path {
        verb: String,
        path: String,
    },
    Resource(ResourceAttributes),
}

/// What a request with this method and this path asks for: "Determine the
/// request verb" in the documentation, and `apiserver/pkg/endpoints/request/
/// requestinfo.go`. `None` if there is no such path.
///
/// The parts of a path are compared like the router compares them: as they are
/// written, a slash too many included, and only a name or a namespace is
/// decoded.
pub fn asked(method: &Method, uri: &Uri) -> Option<Asked> {
    let path = uri.path();
    if PATHS.contains(&path) {
        return Some(on_a_path(method, path));
    }
    let parts: Vec<&str> = path.strip_prefix('/')?.split('/').collect();
    if parts.contains(&"") {
        return None;
    }
    let (group, version, parts) = match parts.as_slice() {
        ["api", version, parts @ ..] => ("", *version, parts),
        ["apis", group, version, parts @ ..] => (*group, *version, parts),
        _ => return None,
    };
    let (namespace, plural, parts) = match parts {
        // A namespace is in itself: what is bound in it can be about it.
        // `status` and `finalize` below it are its own, and no resources in it.
        ["namespaces", name] | ["namespaces", name, "status" | "finalize"] => {
            (Some(*name), "namespaces", &parts[1..])
        }
        ["namespaces", namespace, plural, parts @ ..] => (Some(*namespace), *plural, parts),
        [plural, parts @ ..] => (None, *plural, parts),
        [] => return None,
    };
    let (name, subresource) = match parts {
        [] => ("", ""),
        [name] => (*name, ""),
        [name, subresource] => (*name, *subresource),
        _ => return None,
    };
    let known = RESOURCES
        .iter()
        .find(|r| (r.group, r.version, r.plural) == (group, version, plural))?;
    let fits = match (known.namespaced, namespace) {
        // One object of a namespaced kind is always in one.
        (true, None) => name.is_empty(),
        (true, Some(_)) => true,
        (false, None) => true,
        (false, Some(_)) => plural == "namespaces",
    };
    if !fits || !(subresource.is_empty() || known.subresources.contains(&subresource)) {
        return None;
    }
    let decoded = |part: &str| Some(percent_decode_str(part).decode_utf8().ok()?.into_owned());
    Some(Asked::Resource(ResourceAttributes {
        namespace: decoded(namespace.unwrap_or_default())?,
        verb: verb(method, uri, !name.is_empty())?.into(),
        group: group.into(),
        resource: plural.into(),
        name: decoded(name)?,
        subresource: subresource.into(),
    }))
}

fn on_a_path(method: &Method, path: &str) -> Asked {
    Asked::Path {
        verb: method.as_str().to_lowercase(),
        path: path.into(),
    }
}

/// The verb for a resource. It is empty for a method that has none, and only a
/// rule for every verb fits that.
fn verb(method: &Method, uri: &Uri, one_object: bool) -> Option<&'static str> {
    Some(match *method {
        // The router answers HEAD with the route for GET. What names an object
        // reads that one, whatever its parameters say.
        Method::GET | Method::HEAD => match (one_object, watches(uri)?) {
            (true, _) => "get",
            (false, true) => "watch",
            (false, false) => "list",
        },
        Method::POST => "create",
        Method::PUT => "update",
        Method::PATCH => "patch",
        Method::DELETE if one_object => "delete",
        Method::DELETE => "deletecollection",
        _ => "",
    })
}

/// Whether the parameter `watch` is on: the first one counts, and only `0` and
/// `false` are off (`apimachinery/pkg/runtime/conversion.go`,
/// `Convert_Slice_string_To_bool`).
fn watches(uri: &Uri) -> Option<bool> {
    let Query(parameters) = Query::<Vec<(String, String)>>::try_from_uri(uri).ok()?;
    let watch = parameters.iter().find(|(name, _)| name == "watch");
    Some(is_on(watch.map(|(_, value)| value.as_str())))
}

/// Whether a parameter that is yes or no is on.
pub(crate) fn is_on(value: Option<&str>) -> bool {
    value.is_some_and(|value| value != "0" && !value.eq_ignore_ascii_case("false"))
}

/// Whether `list` has this request. HEAD is the route for GET, without the
/// body.
fn is_in(list: &[(Method, &str)], method: &Method, path: &str) -> bool {
    let method = if method == Method::HEAD {
        &Method::GET
    } else {
        method
    };
    list.iter().any(|(m, p)| m == method && *p == path)
}

// ── The decision ─────────────────────────────────────────────────────────────

/// Decides who may do what, by the roles and bindings in a store.
#[derive(Clone)]
pub struct Access {
    store: Arc<ResourceStore>,
}

/// What becomes of a request.
#[must_use]
pub enum Decision {
    /// It goes on.
    Allowed,
    /// It goes on if [`ObjectCheck::examine`] has nothing against the object in
    /// its body.
    AllowedFor(ObjectCheck),
    /// It goes on with this among its extensions: the route looks at what the
    /// node changes.
    AllowedTo(NodeWriter),
    /// It ends here, with this answer.
    Refused(Refusal),
}

/// The answer to a request that would make an object, see
/// [`Access::no_create`].
#[derive(Clone, Debug)]
pub struct NoCreate(Refusal);

impl IntoResponse for NoCreate {
    fn into_response(self) -> Response {
        self.0.into_response()
    }
}

impl Access {
    pub fn new(store: Arc<ResourceStore>) -> Self {
        Self { store }
    }

    /// Decides about a request of `who`, or of nobody, before its body is read.
    pub fn decide(&self, who: Option<&Identity>, method: &Method, uri: &Uri) -> Decision {
        let path = uri.path();
        if is_in(OPEN, method, path) {
            return Decision::Allowed;
        }
        let Some(who) = who else {
            return Decision::Refused(Refusal::unauthorized());
        };
        let refused = |what: &Asked| Decision::Refused(Refusal::to(who, what));
        let Some(what) = asked(method, uri) else {
            // Nothing is run for it. Whoever may ask every path is told that
            // there is none, and nobody else.
            let what = on_a_path(method, path);
            return match who.is_in(MASTERS) || self.rules_give(who, &what) {
                true => Decision::Refused(Refusal::no_such_path()),
                false => refused(&what),
            };
        };
        if BETWEEN_PEERS.iter().any(|(_, theirs)| *theirs == path) {
            let theirs = is_in(BETWEEN_PEERS, method, path) && who.peer_number().is_some();
            return if theirs {
                Decision::Allowed
            } else {
                refused(&what)
            };
        }
        if who.is_in(MASTERS) {
            return Decision::Allowed;
        }
        let by_a_rule = self.rules_give(who, &what);
        // A node keeps its limits, whatever a rule gives it.
        let writer = match (&what, who.node_name()) {
            (Asked::Resource(object), Some(node)) => NodeWriter::of(node, object),
            _ => None,
        };
        let allowed = || {
            writer
                .clone()
                .map_or(Decision::Allowed, Decision::AllowedTo)
        };
        let check = match (&what, who.node_name()) {
            (Asked::Resource(object), _) if by_a_rule && gives_rights(object) => Check::Rights,
            _ if by_a_rule => return allowed(),
            (Asked::Resource(object), Some(node)) => {
                match node_access::decide(&self.store, node, object, uri) {
                    May::Yes => return allowed(),
                    May::Named(kind) => Check::Named(kind, node.into()),
                    May::No => return refused(&what),
                }
            }
            _ => return refused(&what),
        };
        let Asked::Resource(what) = what else {
            return refused(&what);
        };
        Decision::AllowedFor(ObjectCheck {
            access: self.clone(),
            who: who.clone(),
            what,
            check,
        })
    }

    /// Whether `who` may also make the object that an update or an apply is
    /// about, in case that it is not there. The route gets the answer as an
    /// extension of the request, because only it knows that. `None` if they may,
    /// or if the request makes no object.
    pub fn no_create(&self, who: &Identity, method: &Method, uri: &Uri) -> Option<NoCreate> {
        if !matches!(*method, Method::PUT | Method::PATCH) || who.is_in(MASTERS) {
            return None;
        }
        let Some(Asked::Resource(what)) = asked(method, uri) else {
            return None;
        };
        let what = ResourceAttributes {
            verb: "create".into(),
            ..what
        };
        // The object that is made has the name in the address.
        let its_own = who.node_name().is_some_and(|node| {
            match node_access::decide(&self.store, node, &what, uri) {
                May::Yes => true,
                May::Named(_) => node == what.name && what.subresource.is_empty(),
                May::No => false,
            }
        });
        let what = Asked::Resource(what);
        let may = its_own || self.rules_give(who, &what);
        (!may).then(|| NoCreate(Refusal::to(who, &what)))
    }

    /// Whether one of the rules that `who` has at this moment gives it.
    fn rules_give(&self, who: &Identity, what: &Asked) -> bool {
        let (namespace, resource_attributes, non_resource_attributes) = match what {
            Asked::Resource(what) => (&*what.namespace, Some(what.clone()), None),
            Asked::Path { verb, path } => {
                let (verb, path) = (verb.clone(), path.clone());
                ("", None, Some(NonResourceAttributes { path, verb }))
            }
        };
        let groups = groups_of(who);
        let rules = RbacAuthorizer::from_store(&self.store, &who.user, &groups, namespace);
        let review = rules.review(SubjectAccessReview {
            spec: SubjectAccessReviewSpec {
                user: who.user.clone(),
                groups,
                tenant_id: String::new(),
                resource_attributes,
                non_resource_attributes,
            },
            status: Default::default(),
        });
        review.status.allowed
    }

    /// Whether `who` may do everything in the whole cluster at this moment.
    pub fn may_do_everything(&self, who: &Identity) -> bool {
        who.is_in(MASTERS) || self.has_everything(who, "")
    }

    /// Whether the rules of `who` cover everything there is in `namespace`, or
    /// for `""` in the whole cluster.
    fn has_everything(&self, who: &Identity, namespace: &str) -> bool {
        let star = || vec!["*".to_string()];
        let everything = [
            PolicyRule {
                api_groups: star(),
                resources: star(),
                verbs: star(),
                ..Default::default()
            },
            PolicyRule {
                non_resource_urls: star(),
                verbs: star(),
                ..Default::default()
            },
        ];
        not_covered(&self.rules_of(who, namespace), &everything).is_empty()
    }

    /// The rules that `who` has in `namespace`, and in the whole cluster.
    fn rules_of(&self, who: &Identity, namespace: &str) -> Vec<PolicyRule> {
        let groups = groups_of(who);
        RbacAuthorizer::from_store(&self.store, &who.user, &groups, namespace)
            .rules_for("", &who.user, &groups, namespace)
    }
}

/// The groups of somebody who is known (`apiserver/pkg/authentication/group/
/// authenticated_group_adder.go`).
fn groups_of(who: &Identity) -> Vec<String> {
    let mut groups = who.groups.clone();
    groups.push(AUTHENTICATED.into());
    groups
}

/// Whether it writes a role or a binding.
fn gives_rights(what: &ResourceAttributes) -> bool {
    what.group == RBAC && matches!(what.verb.as_str(), "create" | "update" | "patch")
}

// ── The object in the body ───────────────────────────────────────────────────

/// What there is to see to in the object that a request sends. Whoever it is
/// about has the right to send one, but not every one.
pub struct ObjectCheck {
    access: Access,
    who: Identity,
    what: ResourceAttributes,
    check: Check,
}

enum Check {
    /// It is an object of this kind with the name of the node.
    Named(&'static str, String),
    /// It gives nobody more than its writer has: "Privilege escalation
    /// prevention and bootstrapping" in the documentation, and
    /// `pkg/registry/rbac/*/policybased/storage.go`.
    Rights,
}

impl ObjectCheck {
    /// Looks at the body of the request, which has the type `form`. It is read
    /// like the route reads it, so what is looked at here is what is stored.
    pub fn examine(&self, form: &str, body: &[u8]) -> Result<(), Refusal> {
        match (&self.check, self.what.resource.as_str()) {
            (Check::Named(kind, node), _) => {
                let object = read(form, body, kind)?;
                let sent = object.metadata();
                let here = [&self.what.namespace, ""].contains(&&*sent.namespace);
                if sent.name != *node || !here {
                    return Err(self.refused_for(&sent.name, ""));
                }
                let labels = match *kind {
                    "Node" => not_its_own_labels(&Value::Null, &object.to_object()),
                    _ => Vec::new(),
                };
                if labels.is_empty() {
                    return Ok(());
                }
                let why = format!(": not with the labels {}", labels.join(", "));
                Err(self.refused_for(&sent.name, &why))
            }
            // It is a change to an object, not an object, so what it gives is
            // open. Who may give everything may send it.
            (Check::Rights, _) if self.what.verb == "patch" => match self.has_everything() {
                true => Ok(()),
                false => Err(self.refused_for(&self.what.name, "")),
            },
            (Check::Rights, resource) => {
                let Some(kind) = kinds::by_plural(RBAC, resource) else {
                    return Err(self.refused_for(&self.what.name, ""));
                };
                let mut object = read(form, body, kind.kind)?;
                if !kind.namespaced {
                    in_no_namespace(object.namespace(), kind.kind)?;
                }
                match object {
                    Resource::Role(role) => self.role(role.metadata.name, role.rules, false),
                    Resource::ClusterRole(role) => {
                        let gathers = role.aggregation_rule.is_some();
                        self.role(role.metadata.name, role.rules, gathers)
                    }
                    _ => {
                        if kind.namespaced {
                            object.metadata_mut().namespace = self.what.namespace.clone();
                        }
                        self.binding(object)
                    }
                }
            }
        }
    }

    /// A role has nothing in it that its writer does not have, or its writer
    /// may `escalate`. One that `gathers` the rules of others can have anything
    /// in it later, so that takes everything.
    fn role(
        &self,
        name: String,
        rules: Vec<crate::resources::PolicyRule>,
        gathers: bool,
    ) -> Result<(), Refusal> {
        if self.may("escalate", &self.what.resource, &self.what.name)
            || gathers && self.has_everything()
        {
            return Ok(());
        }
        let wanted: Vec<PolicyRule> = rules.into_iter().map(PolicyRule::from).collect();
        let missing = not_covered(&self.held(), &wanted);
        if gathers {
            Err(self.refused_for(
                &name,
                ": to gather the rules of other roles takes all rights",
            ))
        } else if missing.is_empty() {
            Ok(())
        } else {
            let missing = in_words(&missing);
            Err(self.refused_for(&name, &format!(" with more than they have: {missing}")))
        }
    }

    /// A binding is to a role with nothing in it that its writer does not have,
    /// or its writer may `bind` that role.
    fn binding(&self, object: Resource) -> Result<(), Refusal> {
        let name = object.name().to_owned();
        let Some(binding) = stored_binding(object) else {
            return Err(Refusal::invalid(
                "role_ref names no role that this binding can give",
            ));
        };
        let resource = match binding.role_kind.as_str() {
            "ClusterRole" => "clusterroles",
            _ => "roles",
        };
        if self.may("bind", resource, &binding.role_name) {
            return Ok(());
        }
        let role = stored_role(&self.access.store, &binding);
        if role.is_some_and(|role| not_covered(&self.held(), &role.rules).is_empty()) {
            return Ok(());
        }
        // One answer for a role that gives more and for one that is not there.
        let to = format!(
            " to {} {:?}: they do not have all it gives, or it is not there",
            binding.role_kind, binding.role_name
        );
        Err(self.refused_for(&name, &to))
    }

    /// What the writer has where the object is.
    fn held(&self) -> Vec<PolicyRule> {
        self.access.rules_of(&self.who, &self.what.namespace)
    }

    fn has_everything(&self) -> bool {
        self.access.has_everything(&self.who, &self.what.namespace)
    }

    /// Whether the writer may do `verb` to a role, where the object is.
    fn may(&self, verb: &str, resource: &str, name: &str) -> bool {
        let what = Asked::Resource(ResourceAttributes {
            namespace: self.what.namespace.clone(),
            verb: verb.into(),
            group: RBAC.into(),
            resource: resource.into(),
            name: name.into(),
            subresource: String::new(),
        });
        self.access.rules_give(&self.who, &what)
    }

    fn refused_for(&self, name: &str, why: &str) -> Refusal {
        let what = ResourceAttributes {
            name: name.into(),
            ..self.what.clone()
        };
        let mut refusal = Refusal::to(&self.who, &Asked::Resource(what));
        refusal.message += why;
        refusal
    }
}

/// Reads an object of the kind `kind` like the routes do it.
fn read(form: &str, body: &[u8], kind: &str) -> Result<Resource, Refusal> {
    let kind = kinds::by_kind(kind).ok_or_else(|| format!("there is no kind {kind:?}"));
    let object = kind.and_then(|kind| {
        let object = body::object(form, body, kind).map_err(|refusal| {
            let status = refusal.status();
            json::text(&status, &["message"]).to_string()
        })?;
        Resource::from_object(Arc::new(object))
    });
    object.map_err(|e| Refusal::invalid(format!("the body: {e}")))
}

/// The routes store it as it comes, and find it in no namespace only.
fn in_no_namespace(namespace: &str, kind: &str) -> Result<(), Refusal> {
    match namespace {
        "" => Ok(()),
        _ => Err(Refusal::invalid(format!("a {kind} is in no namespace"))),
    }
}

/// The first few of `rules`, each of one verb on one resource or path.
fn in_words(rules: &[PolicyRule]) -> String {
    const SHOWN: usize = 5;
    let one = |rule: &PolicyRule| {
        let [verb, resource, group, name, path] = [
            &rule.verbs,
            &rule.resources,
            &rule.api_groups,
            &rule.resource_names,
            &rule.non_resource_urls,
        ]
        .map(|list| list.first());
        let verb = verb.map_or("", String::as_str);
        match (resource, path) {
            (Some(resource), _) => {
                let group = group.map_or("", String::as_str);
                let name = name.map_or(String::new(), |name| format!(" {name:?}"));
                format!("{verb} {resource}{name} in API group {group:?}")
            }
            (None, path) => format!("{verb} path {:?}", path.map_or("", String::as_str)),
        }
    };
    let mut words: Vec<String> = rules.iter().take(SHOWN).map(one).collect();
    if rules.len() > SHOWN {
        words.push("and more".into());
    }
    words.join(", ")
}

// ── The answer ───────────────────────────────────────────────────────────────

/// Why a request does not go on, as a `Status` ("Response Status Kind" in the
/// API conventions of Kubernetes). It names what the request has named, and
/// never says whether there is such an object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    code: StatusCode,
    reason: &'static str,
    message: String,
    /// The API group, the resource and the name it is about.
    about: Option<[String; 3]>,
}

impl Refusal {
    fn new(code: StatusCode, reason: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            reason,
            message: message.into(),
            about: None,
        }
    }

    /// For a request of nobody.
    pub fn unauthorized() -> Self {
        Self::new(StatusCode::UNAUTHORIZED, "Unauthorized", "Unauthorized")
    }

    /// For somebody who is known: `who` cannot do `what`.
    pub fn forbidden(who: &Identity, what: impl std::fmt::Display) -> Self {
        let message = format!("forbidden: User {:?} cannot {what}", who.user);
        Self::new(StatusCode::FORBIDDEN, "Forbidden", message)
    }

    fn invalid(message: impl Into<String>) -> Self {
        Self::new(StatusCode::UNPROCESSABLE_ENTITY, "Invalid", message)
    }

    fn no_such_path() -> Self {
        let message = "the server could not find the requested resource";
        Self::new(StatusCode::NOT_FOUND, "NotFound", message)
    }

    /// `endpoints/handlers/responsewriters/errors.go::forbiddenMessage`.
    fn to(who: &Identity, what: &Asked) -> Self {
        let a = match what {
            Asked::Path { verb, path } => {
                return Self::forbidden(who, format_args!("{verb} path {path:?}"));
            }
            Asked::Resource(a) => a,
        };
        let mut about = a.resource.clone();
        if !a.group.is_empty() {
            about += &format!(".{}", a.group);
        }
        if !a.name.is_empty() {
            about += &format!(" {:?}", a.name);
        }
        let mut resource = a.resource.clone();
        if !a.subresource.is_empty() {
            resource += &format!("/{}", a.subresource);
        }
        let scope = match a.namespace.as_str() {
            "" => "at the cluster scope".to_string(),
            namespace => format!("in the namespace {namespace:?}"),
        };
        let message = format!(
            "{about} is forbidden: User {:?} cannot {} resource {resource:?} in API group {:?} \
             {scope}",
            who.user, a.verb, a.group
        );
        Self {
            about: Some([a.group.clone(), a.resource.clone(), a.name.clone()]),
            ..Self::new(StatusCode::FORBIDDEN, "Forbidden", message)
        }
    }

    pub fn code(&self) -> StatusCode {
        self.code
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        let mut status = json!({
            "kind": "Status",
            "apiVersion": "v1",
            "metadata": {},
            "status": "Failure",
            "message": self.message,
            "reason": self.reason,
            "code": self.code.as_u16(),
        });
        if let Some([group, kind, name]) = self.about {
            let mut details = json!({ "kind": kind });
            for (field, value) in [("group", group), ("name", name)] {
                if !value.is_empty() {
                    details[field] = value.into();
                }
            }
            status["details"] = details;
        }
        (self.code, Json(status)).into_response()
    }
}
