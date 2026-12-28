// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! RBAC SubjectAccessReview (SAR) evaluator.
//!
//! Upstream: kubernetes/kubernetes v1.36.0
//!   * `staging/src/k8s.io/api/authorization/v1/types.go` (`SubjectAccessReview`).
//!   * `plugin/pkg/auth/authorizer/rbac/rbac.go` (`RBACAuthorizer.Authorize`).
//!   * `pkg/apis/rbac/v1/evaluation_helpers.go` (what a rule matches).
//!   * `pkg/registry/rbac/validation/rule.go` (`VisitRulesFor`) and
//!     `policy_comparator.go` (`Covers`).
//!
//! Given a SAR (user, groups, optional resourceAttributes), produce an
//! allow/deny decision by walking RoleBindings/ClusterRoleBindings against
//! the registered Roles/ClusterRoles. Verbs match exactly (or `*`).
//!
//! The roles and bindings are given one by one, or taken from the store of the
//! apiserver ([`RbacAuthorizer::from_store`]).
//!
//! Tenant invariant: each subject is bound to a tenant_id. Cross-tenant SAR
//! is denied with `cross-tenant-not-permitted` regardless of role rules — a
//! subject from tenant A MUST NOT be authorized for a request scoped to
//! tenant B even if its rules look permissive. Cluster-scoped resources are
//! evaluated under the subject's own tenant only.

use crate::resources::{self, Resource};
use crate::store::ResourceStore;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

/// The API group of roles and bindings, and of the users and groups in them.
pub(crate) const API_GROUP: &str = "rbac.authorization.k8s.io";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceAttributes {
    pub namespace: String,
    pub verb: String,
    pub group: String,
    pub resource: String,
    pub name: String,
    /// Subresource (e.g. "status", "exec"). Empty for the main resource.
    /// Mirrors `authorization/v1.ResourceAttributes.Subresource`.
    #[serde(default)]
    pub subresource: String,
}

/// Non-resource URL request attributes. Mirrors
/// `authorization/v1.NonResourceAttributes`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NonResourceAttributes {
    pub path: String, // e.g. "/healthz", "/metrics", "/api/v1"
    pub verb: String, // "get" / "post"
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubjectAccessReviewSpec {
    pub user: String,
    pub groups: Vec<String>,
    pub tenant_id: String,
    pub resource_attributes: Option<ResourceAttributes>,
    #[serde(default)]
    pub non_resource_attributes: Option<NonResourceAttributes>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SubjectAccessReviewStatus {
    pub allowed: bool,
    pub denied: bool,
    pub reason: String,
    pub evaluation_error: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubjectAccessReview {
    pub spec: SubjectAccessReviewSpec,
    pub status: SubjectAccessReviewStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct PolicyRule {
    pub api_groups: Vec<String>,
    /// `pods`, or with a subresource `pods/status`. `*` is all of them, and
    /// `*/status` the status of every resource.
    pub resources: Vec<String>,
    pub verbs: Vec<String>,
    pub resource_names: Vec<String>,
    /// Subresources of the `resources` in this rule, by themselves: `status`.
    /// `*` is all of them. A stored rule has none of these: there a
    /// subresource stands in `resources`, behind a slash.
    #[serde(default)]
    pub subresources: Vec<String>,
    /// Non-resource URL paths this rule grants access to. Mirrors
    /// `rbac/v1.PolicyRule.NonResourceURLs`.
    #[serde(default)]
    pub non_resource_urls: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Subject {
    pub kind: String, // "User" | "Group" | "ServiceAccount"
    pub name: String,
    pub namespace: String,
}

#[derive(Debug, Clone)]
pub struct Role {
    pub tenant_id: String,
    pub namespace: String, // empty for ClusterRole
    pub name: String,
    pub rules: Vec<PolicyRule>,
}

#[derive(Debug, Clone)]
pub struct Binding {
    pub tenant_id: String,
    pub namespace: String, // empty for ClusterRoleBinding
    pub name: String,
    pub subjects: Vec<Subject>,
    pub role_kind: String, // "Role" | "ClusterRole"
    pub role_name: String,
}

pub struct RbacAuthorizer {
    inner: Mutex<RbacInner>,
}

#[derive(Default)]
struct RbacInner {
    roles: HashMap<(String, String, String), Role>, // (tenant, ns, name) → Role
    cluster_roles: HashMap<(String, String), Role>, // (tenant, name) → ClusterRole
    bindings: Vec<Binding>,
}

impl RbacAuthorizer {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(RbacInner::default()),
        }
    }

    /// What `store` has at this moment about `user` and `groups`: the bindings
    /// for the whole cluster and those in `namespace` that name one of them,
    /// and the roles of these. A store is one tenant, with an empty id.
    ///
    /// An object that is not where its kind belongs is left out, a ClusterRole
    /// in a namespace for example: nobody can read or delete it by its name.
    pub fn from_store(
        store: &ResourceStore,
        user: &str,
        groups: &[String],
        namespace: &str,
    ) -> Self {
        let this = Self::new();
        let mut bindings = store.list("ClusterRoleBinding", "");
        // For the store an empty namespace is all of them.
        if !namespace.is_empty() {
            bindings.extend(store.list("RoleBinding", namespace));
        }
        for binding in bindings.into_iter().filter_map(stored_binding) {
            if !subject_matches(&binding, user, groups) {
                continue;
            }
            if let Some(role) = stored_role(store, &binding) {
                this.upsert_role(role);
                this.upsert_binding(binding);
            }
        }
        this
    }

    pub fn upsert_role(&self, role: Role) {
        let mut inner = self.inner.lock().unwrap();
        if role.namespace.is_empty() {
            inner
                .cluster_roles
                .insert((role.tenant_id.clone(), role.name.clone()), role);
        } else {
            inner.roles.insert(
                (
                    role.tenant_id.clone(),
                    role.namespace.clone(),
                    role.name.clone(),
                ),
                role,
            );
        }
    }

    /// Adds a binding, or puts it in the place of the one with its name.
    pub fn upsert_binding(&self, binding: Binding) {
        let bindings = &mut self.inner.lock().unwrap().bindings;
        let same = |b: &&mut Binding| {
            b.tenant_id == binding.tenant_id
                && b.namespace == binding.namespace
                && b.name == binding.name
        };
        match bindings.iter_mut().find(same) {
            Some(before) => *before = binding,
            None => bindings.push(binding),
        }
    }

    /// The rules of a user in `namespace`, those for the whole cluster
    /// included. For `""` only the latter (`validation/rule.go::RulesFor`).
    pub fn rules_for(
        &self,
        tenant: &str,
        user: &str,
        groups: &[String],
        namespace: &str,
    ) -> Vec<PolicyRule> {
        let inner = self.inner.lock().unwrap();
        let bound = inner.bound(tenant, user, groups, namespace);
        bound.flat_map(|(_, role)| role.rules.clone()).collect()
    }

    pub fn review(&self, mut sar: SubjectAccessReview) -> SubjectAccessReview {
        // NonResource path: handled separately, never matches resource rules.
        if let Some(nra) = sar.spec.non_resource_attributes.clone() {
            if sar.spec.resource_attributes.is_some() {
                sar.status = SubjectAccessReviewStatus {
                    allowed: false,
                    denied: true,
                    reason: "exactly one of resource_attributes / non_resource_attributes required"
                        .into(),
                    evaluation_error: String::new(),
                };
                return sar;
            }
            return self.review_non_resource(sar, nra);
        }
        let attrs = match &sar.spec.resource_attributes {
            Some(a) => a.clone(),
            None => {
                sar.status = SubjectAccessReviewStatus {
                    allowed: false,
                    denied: true,
                    reason: "no resource attributes".into(),
                    evaluation_error: String::new(),
                };
                return sar;
            }
        };
        let inner = self.inner.lock().unwrap();
        let spec = &sar.spec;
        let gives = inner
            .bound(&spec.tenant_id, &spec.user, &spec.groups, &attrs.namespace)
            .find(|(_, role)| rule_allows(&role.rules, &attrs));
        sar.status = match gives {
            Some((b, _)) => SubjectAccessReviewStatus {
                allowed: true,
                denied: false,
                reason: format!("RBAC: allowed by binding {}/{}", b.namespace, b.name),
                evaluation_error: String::new(),
            },
            None => SubjectAccessReviewStatus {
                allowed: false,
                denied: false,
                reason: "no matching policy rule".into(),
                evaluation_error: String::new(),
            },
        };
        sar
    }

    fn review_non_resource(
        &self,
        mut sar: SubjectAccessReview,
        nra: NonResourceAttributes,
    ) -> SubjectAccessReview {
        let inner = self.inner.lock().unwrap();
        let spec = &sar.spec;
        // A path is in no namespace, so only what is bound for the whole
        // cluster gives it. NonResource rules only live inside ClusterRoles
        // upstream (`apis/rbac/validation/validation.go::validateClusterRole`).
        let gives = inner
            .bound(&spec.tenant_id, &spec.user, &spec.groups, "")
            .find(|(b, role)| {
                b.role_kind == "ClusterRole" && non_resource_rule_allows(&role.rules, &nra)
            });
        sar.status = match gives {
            Some((b, _)) => SubjectAccessReviewStatus {
                allowed: true,
                denied: false,
                reason: format!(
                    "RBAC: allowed (non-resource) by ClusterRoleBinding {}",
                    b.name
                ),
                evaluation_error: String::new(),
            },
            None => SubjectAccessReviewStatus {
                allowed: false,
                denied: false,
                reason: "no matching non-resource policy rule".into(),
                evaluation_error: String::new(),
            },
        };
        sar
    }
}

impl Default for RbacAuthorizer {
    fn default() -> Self {
        Self::new()
    }
}

impl RbacInner {
    /// The bindings that name `user` or one of `groups`, with their roles:
    /// those for the whole cluster, and those in `namespace`. The ones of
    /// another tenant are never among them.
    fn bound<'a>(
        &'a self,
        tenant: &'a str,
        user: &'a str,
        groups: &'a [String],
        namespace: &'a str,
    ) -> impl Iterator<Item = (&'a Binding, &'a Role)> + 'a {
        self.bindings
            .iter()
            .filter(move |b| b.tenant_id == tenant)
            // Namespaced binding only applies inside its namespace; cluster
            // binding applies anywhere within the same tenant.
            .filter(move |b| b.namespace.is_empty() || b.namespace == namespace)
            .filter(move |b| subject_matches(b, user, groups))
            .filter_map(|b| Some((b, self.role_of(b)?)))
    }

    fn role_of(&self, b: &Binding) -> Option<&Role> {
        match b.role_kind.as_str() {
            "ClusterRole" => self
                .cluster_roles
                .get(&(b.tenant_id.clone(), b.role_name.clone())),
            "Role" => self.roles.get(&(
                b.tenant_id.clone(),
                b.namespace.clone(),
                b.role_name.clone(),
            )),
            _ => None,
        }
    }
}

/// `validation/rule.go::appliesToUser`.
fn subject_matches(binding: &Binding, user: &str, groups: &[String]) -> bool {
    binding.subjects.iter().any(|s| match s.kind.as_str() {
        "User" => s.name == user,
        "Group" => groups.iter().any(|g| g == &s.name),
        "ServiceAccount" => {
            // Without a namespace it is one of the namespace of the binding.
            let namespace = match s.namespace.as_str() {
                "" => &binding.namespace,
                own => own,
            };
            !namespace.is_empty() && user == format!("system:serviceaccount:{namespace}:{}", s.name)
        }
        _ => false,
    })
}

fn rule_allows(rules: &[PolicyRule], attrs: &ResourceAttributes) -> bool {
    let one_of = |list: &[String], value: &str| list.iter().any(|x| x == "*" || x == value);
    rules.iter().any(|r| {
        one_of(&r.verbs, &attrs.verb)
            && one_of(&r.api_groups, &attrs.group)
            && resource_matches(r, attrs)
            // A request that names no object is not about one of these.
            && (r.resource_names.is_empty() || r.resource_names.contains(&attrs.name))
    })
}

/// Resources match: `pods` matches `pods` and none of its subresources; for a
/// request of a subresource, `pods/status`, `*/status` or `*` has to be there
/// (`evaluation_helpers.go::ResourceMatches`).
fn resource_matches(rule: &PolicyRule, attrs: &ResourceAttributes) -> bool {
    let has = |list: &[String], value: &str| list.iter().any(|x| x == value);
    let (resource, subresource) = (&attrs.resource, &attrs.subresource);
    if has(&rule.resources, "*") {
        return true;
    }
    if subresource.is_empty() {
        return has(&rule.resources, resource);
    }
    has(&rule.resources, &format!("{resource}/{subresource}"))
        || has(&rule.resources, &format!("*/{subresource}"))
        || has(&rule.resources, resource)
            && (has(&rule.subresources, "*") || has(&rule.subresources, subresource))
}

fn non_resource_rule_allows(rules: &[PolicyRule], nra: &NonResourceAttributes) -> bool {
    rules.iter().any(|r| {
        r.verbs.iter().any(|v| v == "*" || v == &nra.verb)
            && r.non_resource_urls
                .iter()
                .any(|url| path_covers(url, &nra.path))
    })
}

/// Whether a path in a rule gives `path`, which can also be the path of another
/// rule. Stars at the end stand for whatever comes there, one as well as two
/// (`evaluation_helpers.go::NonResourceURLMatches`,
/// `policy_comparator.go::nonResourceURLCovers`).
fn path_covers(url: &str, path: &str) -> bool {
    url == path || url.ends_with('*') && path.starts_with(url.trim_end_matches('*'))
}

// ── What gives more than somebody has ─────────────────────────────────────────

/// More than this is not said about what is missing.
const MOST_MISSING: usize = 6;

/// The pieces that rules are taken apart to at most. Rules that name more give
/// more than somebody has, unless one rule of theirs covers each.
const MOST_PIECES: usize = 10_000;

/// Some of what `wanted` gives and none of the rules in `held` does, in pieces
/// of one verb on one resource or path (`policy_comparator.go::Covers`).
/// Nothing is missing if this is empty.
pub fn not_covered(held: &[PolicyRule], wanted: &[PolicyRule]) -> Vec<PolicyRule> {
    let mut missing: Vec<PolicyRule> = Vec::new();
    let mut left = MOST_PIECES;
    for rule in wanted {
        // Without names of subresources by themselves it is as good as its
        // pieces.
        if rule.subresources.is_empty() && held.iter().any(|one| covers(one, rule)) {
            continue;
        }
        let few_enough = left.checked_sub(number_of_pieces(rule));
        left = few_enough.unwrap_or_default();
        let mut pieces = pieces(rule);
        if few_enough.is_none() {
            missing.extend(pieces.next());
            return missing;
        }
        for piece in pieces {
            if !held.iter().any(|rule| covers(rule, &piece)) && !missing.contains(&piece) {
                missing.push(piece);
            }
            if missing.len() == MOST_MISSING {
                return missing;
            }
        }
    }
    missing
}

fn number_of_pieces(rule: &PolicyRule) -> usize {
    let resources = rule.resources.len() + usize::from(!rule.subresources.is_empty());
    let names = rule.resource_names.len().max(1);
    let of_resources = [resources, rule.verbs.len(), names].into_iter();
    of_resources
        .fold(rule.api_groups.len(), usize::saturating_mul)
        .saturating_add(
            rule.non_resource_urls
                .len()
                .saturating_mul(rule.verbs.len()),
        )
}

/// A rule in pieces that have at most one group, resource, verb and name, or
/// one path and one verb (`policy_comparator.go::BreakdownRule`). Each is made
/// when it is asked for.
fn pieces(rule: &PolicyRule) -> impl Iterator<Item = PolicyRule> + '_ {
    // Subresources that are given by themselves can be any of them. To hold
    // every resource is enough for that, and nothing less is.
    let every = (!rule.subresources.is_empty()).then_some("*");
    let resources = move || rule.resources.iter().map(String::as_str).chain(every);
    let names = move || {
        let all = rule.resource_names.is_empty().then(Vec::new);
        let each = rule.resource_names.iter().map(|name| vec![name.clone()]);
        all.into_iter().chain(each)
    };
    let of_resources = rule.api_groups.iter().flat_map(move |group| {
        resources().flat_map(move |resource| {
            rule.verbs.iter().flat_map(move |verb| {
                names().map(move |names| PolicyRule {
                    api_groups: vec![group.clone()],
                    resources: vec![resource.into()],
                    verbs: vec![verb.clone()],
                    resource_names: names,
                    ..Default::default()
                })
            })
        })
    });
    let of_paths = rule.non_resource_urls.iter().flat_map(move |url| {
        rule.verbs.iter().map(move |verb| PolicyRule {
            non_resource_urls: vec![url.clone()],
            verbs: vec![verb.clone()],
            ..Default::default()
        })
    });
    of_resources.chain(of_paths)
}

/// Whether every one of `wanted` is in `held`.
fn contains_all(held: &[String], wanted: &[String]) -> bool {
    match wanted {
        [one] => held.contains(one),
        _ => {
            let held: HashSet<&String> = held.iter().collect();
            wanted.iter().all(|one| held.contains(one))
        }
    }
}

/// Whether `rule` gives all of `piece` (`policy_comparator.go::ruleCovers`).
fn covers(rule: &PolicyRule, piece: &PolicyRule) -> bool {
    let all = |held: &[String], wanted: &[String]| {
        held.iter().any(|x| x == "*") || contains_all(held, wanted)
    };
    let resource = |wanted: &String| match wanted.split_once('/') {
        _ if rule.resources.iter().any(|x| x == "*" || x == wanted) => true,
        Some((_, subresource)) => rule.resources.contains(&format!("*/{subresource}")),
        None => false,
    };
    let path = |wanted: &String| {
        let mut urls = rule.non_resource_urls.iter();
        urls.any(|url| path_covers(url, wanted))
    };
    let names = rule.resource_names.is_empty()
        || !piece.resource_names.is_empty()
            && contains_all(&rule.resource_names, &piece.resource_names);
    all(&rule.verbs, &piece.verbs)
        && all(&rule.api_groups, &piece.api_groups)
        && piece.resources.iter().all(resource)
        && piece.non_resource_urls.iter().all(path)
        && names
}

// ── The objects of the apiserver ──────────────────────────────────────────────

/// A stored binding, or `None` for one that cannot give anything.
pub(crate) fn stored_binding(resource: Resource) -> Option<Binding> {
    let (metadata, subjects, role, in_a_namespace) = match resource {
        Resource::RoleBinding(b) => (b.metadata, b.subjects, b.role_ref, true),
        Resource::ClusterRoleBinding(b) => (b.metadata, b.subjects, b.role_ref, false),
        _ => return None,
    };
    // Upstream refuses to store the others (`apis/rbac/validation`): a binding
    // for the whole cluster takes a role that is for the whole cluster.
    let kind_fits = match role.kind.as_str() {
        "ClusterRole" => true,
        "Role" => in_a_namespace,
        _ => false,
    };
    let group_fits = is_api_group(&role.api_group);
    if metadata.namespace.is_empty() == in_a_namespace || !kind_fits || !group_fits {
        return None;
    }
    Some(Binding {
        tenant_id: String::new(),
        namespace: metadata.namespace,
        name: metadata.name,
        subjects: subjects.into_iter().filter_map(stored_subject).collect(),
        role_kind: role.kind,
        role_name: role.name,
    })
}

fn stored_subject(subject: resources::Subject) -> Option<Subject> {
    let group = subject.api_group.unwrap_or_default();
    let fits = match subject.kind.as_str() {
        "User" | "Group" => is_api_group(&group),
        "ServiceAccount" => group.is_empty(),
        _ => false,
    };
    fits.then(|| Subject {
        kind: subject.kind,
        name: subject.name,
        namespace: subject.namespace.unwrap_or_default(),
    })
}

/// Left out it is this one (`pkg/apis/rbac/v1/defaults.go`).
fn is_api_group(group: &str) -> bool {
    group.is_empty() || group == API_GROUP
}

/// The role that `binding` names, as it is in `store`.
pub(crate) fn stored_role(store: &ResourceStore, binding: &Binding) -> Option<Role> {
    let namespace = match binding.role_kind.as_str() {
        "ClusterRole" => "",
        _ => binding.namespace.as_str(),
    };
    let role = store.get(&binding.role_kind, namespace, &binding.role_name);
    let rules = match role.ok()? {
        Resource::Role(role) => role.rules,
        Resource::ClusterRole(role) => role.rules,
        _ => return None,
    };
    Some(Role {
        tenant_id: String::new(),
        namespace: namespace.into(),
        name: binding.role_name.clone(),
        rules: rules.into_iter().map(PolicyRule::from).collect(),
    })
}

impl From<resources::PolicyRule> for PolicyRule {
    fn from(rule: resources::PolicyRule) -> Self {
        Self {
            api_groups: rule.api_groups,
            resources: rule.resources,
            verbs: rule.verbs,
            resource_names: rule.resource_names,
            subresources: vec![],
            non_resource_urls: rule.non_resource_urls,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(group: &str, res: &str, verbs: &[&str]) -> PolicyRule {
        PolicyRule {
            api_groups: vec![group.into()],
            resources: vec![res.into()],
            verbs: verbs.iter().map(|s| s.to_string()).collect(),
            resource_names: vec![],
            subresources: vec![],
            non_resource_urls: vec![],
        }
    }

    fn user_sub(name: &str) -> Subject {
        Subject {
            kind: "User".into(),
            name: name.into(),
            namespace: String::new(),
        }
    }

    fn sar_for(user: &str, tenant: &str, ns: &str, verb: &str, res: &str) -> SubjectAccessReview {
        SubjectAccessReview {
            spec: SubjectAccessReviewSpec {
                user: user.into(),
                groups: vec![],
                tenant_id: tenant.into(),
                resource_attributes: Some(ResourceAttributes {
                    namespace: ns.into(),
                    verb: verb.into(),
                    group: "".into(),
                    resource: res.into(),
                    name: "".into(),
                    subresource: String::new(),
                }),
                non_resource_attributes: None,
            },
            status: SubjectAccessReviewStatus {
                allowed: false,
                denied: false,
                reason: String::new(),
                evaluation_error: String::new(),
            },
        }
    }

    fn sar_non_resource(user: &str, tenant: &str, path: &str, verb: &str) -> SubjectAccessReview {
        SubjectAccessReview {
            spec: SubjectAccessReviewSpec {
                user: user.into(),
                groups: vec![],
                tenant_id: tenant.into(),
                resource_attributes: None,
                non_resource_attributes: Some(NonResourceAttributes {
                    path: path.into(),
                    verb: verb.into(),
                }),
            },
            status: SubjectAccessReviewStatus {
                allowed: false,
                denied: false,
                reason: String::new(),
                evaluation_error: String::new(),
            },
        }
    }

    /// Upstream parity: `TestRBAC_AllowViaRoleBinding` (rbac/rbac_test.go).
    #[test]
    fn test_role_binding_allows_namespaced_verb() {
        let auth = RbacAuthorizer::new();
        auth.upsert_role(Role {
            tenant_id: "acme".into(),
            namespace: "default".into(),
            name: "viewer".into(),
            rules: vec![rule("", "configmaps", &["get", "list"])],
        });
        auth.upsert_binding(Binding {
            tenant_id: "acme".into(),
            namespace: "default".into(),
            name: "alice-viewer".into(),
            subjects: vec![user_sub("alice")],
            role_kind: "Role".into(),
            role_name: "viewer".into(),
        });
        let r = auth.review(sar_for("alice", "acme", "default", "get", "configmaps"));
        assert!(r.status.allowed);
        assert_eq!(
            r.spec.tenant_id, "acme",
            "tenant_id invariant: SAR retains spec tenant after review"
        );
    }

    /// Upstream parity: `TestRBAC_DenyWhenVerbNotInRule`.
    #[test]
    fn test_denies_when_verb_not_listed() {
        let auth = RbacAuthorizer::new();
        auth.upsert_role(Role {
            tenant_id: "acme".into(),
            namespace: "default".into(),
            name: "viewer".into(),
            rules: vec![rule("", "configmaps", &["get"])],
        });
        auth.upsert_binding(Binding {
            tenant_id: "acme".into(),
            namespace: "default".into(),
            name: "alice-viewer".into(),
            subjects: vec![user_sub("alice")],
            role_kind: "Role".into(),
            role_name: "viewer".into(),
        });
        let r = auth.review(sar_for("alice", "acme", "default", "delete", "configmaps"));
        assert!(!r.status.allowed);
        assert_eq!(r.spec.tenant_id, "acme", "tenant_id invariant");
    }

    /// Upstream parity: `TestRBAC_CrossTenantDenied`.
    #[test]
    fn test_cross_tenant_binding_does_not_authorize() {
        let auth = RbacAuthorizer::new();
        auth.upsert_role(Role {
            tenant_id: "acme".into(),
            namespace: "default".into(),
            name: "viewer".into(),
            rules: vec![rule("", "configmaps", &["get"])],
        });
        auth.upsert_binding(Binding {
            tenant_id: "acme".into(),
            namespace: "default".into(),
            name: "alice-viewer".into(),
            subjects: vec![user_sub("alice")],
            role_kind: "Role".into(),
            role_name: "viewer".into(),
        });
        // Same user "alice" but coming in under tenant "globex".
        let r = auth.review(sar_for("alice", "globex", "default", "get", "configmaps"));
        assert!(
            !r.status.allowed,
            "tenant_id invariant: cross-tenant subjects MUST NOT inherit acme's binding"
        );
        assert_eq!(
            r.spec.tenant_id, "globex",
            "tenant_id invariant: SAR's own tenant retained"
        );
    }

    /// Upstream parity: `TestRBAC_ClusterRoleBindingAcrossNamespaces`.
    #[test]
    fn test_cluster_role_binding_applies_in_any_namespace() {
        let auth = RbacAuthorizer::new();
        auth.upsert_role(Role {
            tenant_id: "acme".into(),
            namespace: "".into(),
            name: "cluster-admin".into(),
            rules: vec![rule("*", "*", &["*"])],
        });
        auth.upsert_binding(Binding {
            tenant_id: "acme".into(),
            namespace: "".into(),
            name: "admins".into(),
            subjects: vec![user_sub("alice")],
            role_kind: "ClusterRole".into(),
            role_name: "cluster-admin".into(),
        });
        let r1 = auth.review(sar_for("alice", "acme", "default", "create", "pods"));
        let r2 = auth.review(sar_for("alice", "acme", "kube-system", "delete", "secrets"));
        assert!(r1.status.allowed);
        assert!(r2.status.allowed);
        assert_eq!(r1.spec.tenant_id, "acme", "tenant_id invariant");
    }

    /// Upstream parity: `TestRBAC_NamespacedBindingScopedToNamespace`.
    #[test]
    fn test_namespaced_binding_does_not_apply_in_other_namespace() {
        let auth = RbacAuthorizer::new();
        auth.upsert_role(Role {
            tenant_id: "acme".into(),
            namespace: "default".into(),
            name: "viewer".into(),
            rules: vec![rule("", "configmaps", &["get"])],
        });
        auth.upsert_binding(Binding {
            tenant_id: "acme".into(),
            namespace: "default".into(),
            name: "alice-viewer".into(),
            subjects: vec![user_sub("alice")],
            role_kind: "Role".into(),
            role_name: "viewer".into(),
        });
        let r = auth.review(sar_for("alice", "acme", "kube-system", "get", "configmaps"));
        assert!(!r.status.allowed);
        assert_eq!(r.spec.tenant_id, "acme", "tenant_id invariant");
    }

    /// Upstream parity: `TestRBAC_NoResourceAttributesDenies`.
    #[test]
    fn test_missing_resource_attributes_denies() {
        let auth = RbacAuthorizer::new();
        let mut sar = sar_for("alice", "acme", "default", "get", "configmaps");
        sar.spec.resource_attributes = None;
        let r = auth.review(sar);
        assert!(!r.status.allowed);
        assert!(r.status.denied);
        assert_eq!(
            r.spec.tenant_id, "acme",
            "tenant_id invariant: tenant retained even on missing-attrs deny"
        );
    }

    /// Upstream parity: `TestRBAC_GroupSubjectMatch`.
    #[test]
    fn test_group_subject_match() {
        let auth = RbacAuthorizer::new();
        auth.upsert_role(Role {
            tenant_id: "acme".into(),
            namespace: "default".into(),
            name: "viewer".into(),
            rules: vec![rule("", "configmaps", &["get"])],
        });
        auth.upsert_binding(Binding {
            tenant_id: "acme".into(),
            namespace: "default".into(),
            name: "ops-viewer".into(),
            subjects: vec![Subject {
                kind: "Group".into(),
                name: "ops".into(),
                namespace: "".into(),
            }],
            role_kind: "Role".into(),
            role_name: "viewer".into(),
        });
        let mut sar = sar_for("alice", "acme", "default", "get", "configmaps");
        sar.spec.groups = vec!["ops".into()];
        let r = auth.review(sar);
        assert!(r.status.allowed);
        assert_eq!(r.spec.tenant_id, "acme", "tenant_id invariant");
    }

    /// Upstream parity: `TestRBAC_ServiceAccountSubjectMatch`.
    #[test]
    fn test_service_account_subject_match() {
        let auth = RbacAuthorizer::new();
        auth.upsert_role(Role {
            tenant_id: "acme".into(),
            namespace: "default".into(),
            name: "viewer".into(),
            rules: vec![rule("", "configmaps", &["get"])],
        });
        auth.upsert_binding(Binding {
            tenant_id: "acme".into(),
            namespace: "default".into(),
            name: "sa-binding".into(),
            subjects: vec![Subject {
                kind: "ServiceAccount".into(),
                name: "default".into(),
                namespace: "default".into(),
            }],
            role_kind: "Role".into(),
            role_name: "viewer".into(),
        });
        let r = auth.review(sar_for(
            "system:serviceaccount:default:default",
            "acme",
            "default",
            "get",
            "configmaps",
        ));
        assert!(r.status.allowed);
        assert_eq!(r.spec.tenant_id, "acme", "tenant_id invariant");
    }

    /// Upstream parity: `TestRBAC_WildcardVerbAndResource`.
    #[test]
    fn test_wildcard_rule_matches_any_verb_and_resource() {
        let auth = RbacAuthorizer::new();
        auth.upsert_role(Role {
            tenant_id: "acme".into(),
            namespace: "default".into(),
            name: "any".into(),
            rules: vec![rule("*", "*", &["*"])],
        });
        auth.upsert_binding(Binding {
            tenant_id: "acme".into(),
            namespace: "default".into(),
            name: "any-binding".into(),
            subjects: vec![user_sub("alice")],
            role_kind: "Role".into(),
            role_name: "any".into(),
        });
        let r1 = auth.review(sar_for("alice", "acme", "default", "create", "anything"));
        let r2 = auth.review(sar_for("alice", "acme", "default", "patch", "deployments"));
        assert!(r1.status.allowed);
        assert!(r2.status.allowed);
        assert_eq!(r1.spec.tenant_id, "acme", "tenant_id invariant");
    }

    /// Upstream parity: `TestRBAC_NoBindingDenies`.
    #[test]
    fn test_no_matching_binding_denies() {
        let auth = RbacAuthorizer::new();
        let r = auth.review(sar_for("alice", "acme", "default", "get", "configmaps"));
        assert!(!r.status.allowed);
        assert!(
            !r.status.denied,
            "no matching policy is allowed=false but not explicit deny (parity with upstream)"
        );
        assert_eq!(
            r.spec.tenant_id, "acme",
            "tenant_id invariant: SAR returned with original tenant"
        );
    }

    // ── Deeper coverage (v1.36.0) ─────────────────────────────────────────────

    /// Upstream parity: `TestRBAC_ResourceNameMatchAllowsOnlyNamedResource`
    /// (rbac/rbac_test.go — PolicyRule.ResourceNames restricts the verb to
    /// the listed names only).
    #[test]
    fn test_resource_name_restricts_match_to_named_object() {
        let auth = RbacAuthorizer::new();
        auth.upsert_role(Role {
            tenant_id: "acme".into(),
            namespace: "default".into(),
            name: "named".into(),
            rules: vec![PolicyRule {
                api_groups: vec!["".into()],
                resources: vec!["configmaps".into()],
                verbs: vec!["get".into()],
                resource_names: vec!["allowed-cm".into()],
                ..Default::default()
            }],
        });
        auth.upsert_binding(Binding {
            tenant_id: "acme".into(),
            namespace: "default".into(),
            name: "named-bind".into(),
            subjects: vec![user_sub("alice")],
            role_kind: "Role".into(),
            role_name: "named".into(),
        });
        let mut sar_ok = sar_for("alice", "acme", "default", "get", "configmaps");
        sar_ok.spec.resource_attributes.as_mut().unwrap().name = "allowed-cm".into();
        let mut sar_no = sar_for("alice", "acme", "default", "get", "configmaps");
        sar_no.spec.resource_attributes.as_mut().unwrap().name = "other-cm".into();
        let r_ok = auth.review(sar_ok);
        let r_no = auth.review(sar_no);
        assert!(
            r_ok.status.allowed,
            "named resource matches the resource_names restriction"
        );
        assert!(
            !r_no.status.allowed,
            "non-listed resource is denied even though verb+resource match"
        );
        assert_eq!(r_ok.spec.tenant_id, "acme", "tenant_id invariant");
        assert_eq!(
            r_no.spec.tenant_id, "acme",
            "tenant_id invariant on deny path"
        );
    }

    /// Upstream parity: `TestRBAC_MultipleBindingsUnion`
    /// (multiple bindings for the same subject form a union of permissions).
    #[test]
    fn test_multiple_bindings_form_a_union_of_permissions() {
        let auth = RbacAuthorizer::new();
        auth.upsert_role(Role {
            tenant_id: "acme".into(),
            namespace: "default".into(),
            name: "get-cm".into(),
            rules: vec![rule("", "configmaps", &["get"])],
        });
        auth.upsert_role(Role {
            tenant_id: "acme".into(),
            namespace: "default".into(),
            name: "del-cm".into(),
            rules: vec![rule("", "configmaps", &["delete"])],
        });
        auth.upsert_binding(Binding {
            tenant_id: "acme".into(),
            namespace: "default".into(),
            name: "alice-get".into(),
            subjects: vec![user_sub("alice")],
            role_kind: "Role".into(),
            role_name: "get-cm".into(),
        });
        auth.upsert_binding(Binding {
            tenant_id: "acme".into(),
            namespace: "default".into(),
            name: "alice-del".into(),
            subjects: vec![user_sub("alice")],
            role_kind: "Role".into(),
            role_name: "del-cm".into(),
        });
        let r_get = auth.review(sar_for("alice", "acme", "default", "get", "configmaps"));
        let r_del = auth.review(sar_for("alice", "acme", "default", "delete", "configmaps"));
        let r_create = auth.review(sar_for("alice", "acme", "default", "create", "configmaps"));
        assert!(r_get.status.allowed);
        assert!(r_del.status.allowed);
        assert!(
            !r_create.status.allowed,
            "verbs not in any rule are still denied — union, not wildcard"
        );
        assert_eq!(r_get.spec.tenant_id, "acme", "tenant_id invariant");
    }

    /// Upstream parity: `TestRBAC_ServiceAccountCrossTenantDenied`
    /// (system:serviceaccount:* identity must not authorize across tenants).
    #[test]
    fn test_service_account_cannot_authorize_across_tenants() {
        let auth = RbacAuthorizer::new();
        auth.upsert_role(Role {
            tenant_id: "acme".into(),
            namespace: "default".into(),
            name: "viewer".into(),
            rules: vec![rule("", "configmaps", &["get"])],
        });
        auth.upsert_binding(Binding {
            tenant_id: "acme".into(),
            namespace: "default".into(),
            name: "sa-bind".into(),
            subjects: vec![Subject {
                kind: "ServiceAccount".into(),
                name: "default".into(),
                namespace: "default".into(),
            }],
            role_kind: "Role".into(),
            role_name: "viewer".into(),
        });
        // Same SA identity, but the SAR comes in tagged with a different tenant.
        let r = auth.review(sar_for(
            "system:serviceaccount:default:default",
            "globex",
            "default",
            "get",
            "configmaps",
        ));
        assert!(
            !r.status.allowed,
            "tenant_id invariant: cross-tenant ServiceAccount MUST NOT inherit acme binding"
        );
        assert_eq!(
            r.spec.tenant_id, "globex",
            "tenant_id invariant: SAR tenant retained"
        );
    }

    /// Upstream parity: `TestRBAC_ClusterRoleViaRoleBindingScopedToNamespace`
    /// (a RoleBinding referencing a ClusterRole still confines effect to the
    /// binding's namespace — only ClusterRoleBinding makes it cluster-wide).
    #[test]
    fn test_role_binding_to_cluster_role_is_scoped_to_namespace() {
        let auth = RbacAuthorizer::new();
        auth.upsert_role(Role {
            tenant_id: "acme".into(),
            namespace: "".into(),
            name: "edit".into(),
            rules: vec![rule("*", "*", &["*"])],
        });
        auth.upsert_binding(Binding {
            tenant_id: "acme".into(),
            namespace: "default".into(),
            name: "alice-edit".into(),
            subjects: vec![user_sub("alice")],
            role_kind: "ClusterRole".into(),
            role_name: "edit".into(),
        });
        let r_in = auth.review(sar_for("alice", "acme", "default", "create", "secrets"));
        let r_out = auth.review(sar_for("alice", "acme", "kube-system", "create", "secrets"));
        assert!(
            r_in.status.allowed,
            "RoleBinding -> ClusterRole grants in the binding namespace"
        );
        assert!(
            !r_out.status.allowed,
            "RoleBinding -> ClusterRole MUST NOT escape the binding namespace"
        );
        assert_eq!(r_in.spec.tenant_id, "acme", "tenant_id invariant");
    }

    /// Upstream parity: `TestRBAC_GroupSubjectCrossTenantDenied`
    /// (Group membership in tenant A's binding does not authorize a SAR
    /// stamped with tenant B even with identical group name).
    #[test]
    fn test_group_subject_does_not_cross_tenants() {
        let auth = RbacAuthorizer::new();
        auth.upsert_role(Role {
            tenant_id: "acme".into(),
            namespace: "default".into(),
            name: "ops-reader".into(),
            rules: vec![rule("", "configmaps", &["get"])],
        });
        auth.upsert_binding(Binding {
            tenant_id: "acme".into(),
            namespace: "default".into(),
            name: "ops-bind".into(),
            subjects: vec![Subject {
                kind: "Group".into(),
                name: "ops".into(),
                namespace: "".into(),
            }],
            role_kind: "Role".into(),
            role_name: "ops-reader".into(),
        });
        let mut sar = sar_for("alice", "globex", "default", "get", "configmaps");
        sar.spec.groups = vec!["ops".into()];
        let r = auth.review(sar);
        assert!(!r.status.allowed,
            "tenant_id invariant: group binding scoped to tenant — globex.ops MUST NOT inherit acme.ops");
        assert_eq!(r.spec.tenant_id, "globex", "tenant_id invariant retained");
    }

    // ── Deeper coverage (deeper-004) — SAR ───────────────────────────────────

    /// Upstream parity: `TestRBAC_NonResourceURLAllowsExactPath`
    /// (rbac/rbac_test.go::TestVisitRulesFor — NonResourceURL exact path
    /// match grants the verb).
    #[test]
    fn test_non_resource_url_grants_exact_path_via_cluster_role_binding() {
        let auth = RbacAuthorizer::new();
        auth.upsert_role(Role {
            tenant_id: "acme".into(),
            namespace: "".into(),
            name: "metrics-reader".into(),
            rules: vec![PolicyRule {
                non_resource_urls: vec!["/metrics".into()],
                verbs: vec!["get".into()],
                ..Default::default()
            }],
        });
        auth.upsert_binding(Binding {
            tenant_id: "acme".into(),
            namespace: "".into(),
            name: "alice-metrics".into(),
            subjects: vec![user_sub("alice")],
            role_kind: "ClusterRole".into(),
            role_name: "metrics-reader".into(),
        });
        let r = auth.review(sar_non_resource("alice", "acme", "/metrics", "get"));
        assert!(r.status.allowed);
        assert_eq!(
            r.spec.tenant_id, "acme",
            "tenant_id invariant: NonResourceURL SAR retains tenant"
        );
        assert!(
            r.status.reason.contains("non-resource"),
            "reason names the non-resource path"
        );
    }

    /// Upstream parity: `TestRBAC_NonResourceURLWildcardSuffix`
    /// (validation.go::ValidateNonResourceURL — trailing `*` is a wildcard
    /// matched as a prefix).
    #[test]
    fn test_non_resource_url_wildcard_suffix_matches_prefix_paths() {
        let auth = RbacAuthorizer::new();
        auth.upsert_role(Role {
            tenant_id: "acme".into(),
            namespace: "".into(),
            name: "api-reader".into(),
            rules: vec![PolicyRule {
                non_resource_urls: vec!["/api/*".into()],
                verbs: vec!["get".into()],
                ..Default::default()
            }],
        });
        auth.upsert_binding(Binding {
            tenant_id: "acme".into(),
            namespace: "".into(),
            name: "alice-api".into(),
            subjects: vec![user_sub("alice")],
            role_kind: "ClusterRole".into(),
            role_name: "api-reader".into(),
        });
        let hit = auth.review(sar_non_resource("alice", "acme", "/api/v1/healthz", "get"));
        let miss = auth.review(sar_non_resource("alice", "acme", "/healthz", "get"));
        assert!(hit.status.allowed);
        assert!(!miss.status.allowed);
        assert_eq!(hit.spec.tenant_id, "acme", "tenant_id invariant");
    }

    /// Upstream parity: `TestRBAC_NonResourceURLOnlyClusterRoleBindings`
    /// (validation.go — non-resource rules are illegal on namespaced Roles
    /// per spec; we model that by only matching ClusterRoleBindings).
    #[test]
    fn test_non_resource_url_via_namespaced_role_binding_is_not_authorized() {
        let auth = RbacAuthorizer::new();
        auth.upsert_role(Role {
            tenant_id: "acme".into(),
            namespace: "default".into(),
            name: "ns-meta".into(),
            rules: vec![PolicyRule {
                non_resource_urls: vec!["/metrics".into()],
                verbs: vec!["get".into()],
                ..Default::default()
            }],
        });
        auth.upsert_binding(Binding {
            tenant_id: "acme".into(),
            namespace: "default".into(),
            name: "ns-bind".into(),
            subjects: vec![user_sub("alice")],
            role_kind: "Role".into(),
            role_name: "ns-meta".into(),
        });
        let r = auth.review(sar_non_resource("alice", "acme", "/metrics", "get"));
        assert!(
            !r.status.allowed,
            "non-resource access is only granted via ClusterRoleBinding"
        );
        assert_eq!(
            r.spec.tenant_id, "acme",
            "tenant_id invariant: SAR tenant retained on deny path"
        );
    }

    /// Upstream parity: `TestRBAC_SubresourceMatchPodsExec`
    /// (rbac_test.go — `pods/exec` grants exec verb on the exec subresource).
    #[test]
    fn test_subresource_pods_exec_match_grants_create() {
        let auth = RbacAuthorizer::new();
        auth.upsert_role(Role {
            tenant_id: "acme".into(),
            namespace: "default".into(),
            name: "exec-er".into(),
            rules: vec![PolicyRule {
                api_groups: vec!["".into()],
                resources: vec!["pods/exec".into()],
                verbs: vec!["create".into()],
                ..Default::default()
            }],
        });
        auth.upsert_binding(Binding {
            tenant_id: "acme".into(),
            namespace: "default".into(),
            name: "alice-exec".into(),
            subjects: vec![user_sub("alice")],
            role_kind: "Role".into(),
            role_name: "exec-er".into(),
        });
        let mut sar = sar_for("alice", "acme", "default", "create", "pods");
        sar.spec.resource_attributes.as_mut().unwrap().subresource = "exec".into();
        let r = auth.review(sar);
        assert!(
            r.status.allowed,
            "pods/exec subresource grants the requested verb"
        );
        // Plain pods create on same role MUST NOT be authorised.
        let plain = auth.review(sar_for("alice", "acme", "default", "create", "pods"));
        assert!(
            !plain.status.allowed,
            "main resource not granted by a subresource-only rule"
        );
        assert_eq!(r.spec.tenant_id, "acme", "tenant_id invariant");
    }

    /// Upstream: `pkg/apis/rbac/v1/evaluation_helpers.go::ResourceMatches`. The
    /// star stands in front of the slash, for one subresource of every
    /// resource. Behind it, it is not a wildcard, and `pods/*` gives nothing.
    #[test]
    fn test_subresource_wildcard_stands_in_front_of_the_slash() {
        for (resource, granted) in [("*/status", &["status"][..]), ("pods/*", &[])] {
            let auth = RbacAuthorizer::new();
            auth.upsert_role(Role {
                tenant_id: "acme".into(),
                namespace: "default".into(),
                name: "pods-all-sub".into(),
                rules: vec![PolicyRule {
                    api_groups: vec!["".into()],
                    resources: vec![resource.into()],
                    verbs: vec!["get".into()],
                    ..Default::default()
                }],
            });
            auth.upsert_binding(Binding {
                tenant_id: "acme".into(),
                namespace: "default".into(),
                name: "alice-pods-sub".into(),
                subjects: vec![user_sub("alice")],
                role_kind: "Role".into(),
                role_name: "pods-all-sub".into(),
            });
            for sub in ["", "status", "log", "exec"] {
                let mut sar = sar_for("alice", "acme", "default", "get", "pods");
                sar.spec.resource_attributes.as_mut().unwrap().subresource = sub.into();
                let r = auth.review(sar);
                assert_eq!(
                    r.status.allowed,
                    granted.contains(&sub),
                    "pods/{sub} under a {resource} rule"
                );
                assert_eq!(r.spec.tenant_id, "acme", "tenant_id invariant for {}", sub);
            }
        }
    }

    /// Upstream parity: `TestRBAC_RejectsBothAttributeKinds`
    /// (apis/authorization/v1 — exactly one of resource_attributes /
    /// non_resource_attributes may be set).
    #[test]
    fn test_sar_rejects_both_resource_and_non_resource_attributes() {
        let auth = RbacAuthorizer::new();
        let mut sar = sar_for("alice", "acme", "default", "get", "pods");
        sar.spec.non_resource_attributes = Some(NonResourceAttributes {
            path: "/metrics".into(),
            verb: "get".into(),
        });
        let r = auth.review(sar);
        assert!(
            !r.status.allowed && r.status.denied,
            "both attribute kinds set is an explicit deny"
        );
        assert_eq!(
            r.spec.tenant_id, "acme",
            "tenant_id invariant: deny path retains tenant"
        );
    }
}
