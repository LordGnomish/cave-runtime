// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What a rule gives, as Kubernetes documents it: "Using RBAC Authorization",
//! the comments in `staging/src/k8s.io/api/rbac/v1/types.go`, and the code that
//! reads the rules, `pkg/apis/rbac/v1/evaluation_helpers.go`,
//! `pkg/registry/rbac/validation` and `plugin/pkg/auth/authorizer/rbac`
//! (kubernetes/kubernetes v1.36.0, Apache-2.0).

use cave_apiserver::rbac::{
    not_covered, Binding, NonResourceAttributes, PolicyRule, RbacAuthorizer, ResourceAttributes,
    Role, Subject, SubjectAccessReview, SubjectAccessReviewSpec, SubjectAccessReviewStatus,
};

const TENANT: &str = "acme";

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| value.to_string()).collect()
}

/// `verbs` on `resources` of `group`.
fn rule(group: &str, resources: &[&str], verbs: &[&str]) -> PolicyRule {
    PolicyRule {
        api_groups: strings(&[group]),
        resources: strings(resources),
        verbs: strings(verbs),
        ..Default::default()
    }
}

/// The same for the objects with these names only.
fn named(rule: PolicyRule, names: &[&str]) -> PolicyRule {
    PolicyRule {
        resource_names: strings(names),
        ..rule
    }
}

fn paths(urls: &[&str], verbs: &[&str]) -> PolicyRule {
    PolicyRule {
        non_resource_urls: strings(urls),
        verbs: strings(verbs),
        ..Default::default()
    }
}

fn subject(kind: &str, name: &str, namespace: &str) -> Subject {
    Subject {
        kind: kind.into(),
        name: name.into(),
        namespace: namespace.into(),
    }
}

/// `rules` as a ClusterRole, bound to the user `alice`: in `namespace`, or for
/// `""` in the whole cluster.
fn alice_has(rules: Vec<PolicyRule>, namespace: &str) -> RbacAuthorizer {
    let rbac = RbacAuthorizer::new();
    rbac.upsert_role(Role {
        tenant_id: TENANT.into(),
        namespace: String::new(),
        name: "role".into(),
        rules,
    });
    rbac.upsert_binding(binding(namespace, vec![subject("User", "alice", "")]));
    rbac
}

fn binding(namespace: &str, subjects: Vec<Subject>) -> Binding {
    Binding {
        tenant_id: TENANT.into(),
        namespace: namespace.into(),
        name: "binding".into(),
        subjects,
        role_kind: "ClusterRole".into(),
        role_name: "role".into(),
    }
}

fn asks(rbac: &RbacAuthorizer, user: &str, what: Result<ResourceAttributes, &str>) -> bool {
    let (resource_attributes, non_resource_attributes) = match what {
        Ok(resource) => (Some(resource), None),
        Err(path) => (
            None,
            Some(NonResourceAttributes {
                path: path.into(),
                verb: "get".into(),
            }),
        ),
    };
    let answer = rbac.review(SubjectAccessReview {
        spec: SubjectAccessReviewSpec {
            user: user.into(),
            groups: vec![],
            tenant_id: TENANT.into(),
            resource_attributes,
            non_resource_attributes,
        },
        status: SubjectAccessReviewStatus {
            allowed: false,
            denied: false,
            reason: String::new(),
            evaluation_error: String::new(),
        },
    });
    answer.status.allowed
}

/// `verb` on `resource` in the namespace `demo`, where `resource` is
/// `<group>:<resource>[/<subresource>][=<name>]`.
fn wants(verb: &str, resource: &str) -> Result<ResourceAttributes, &'static str> {
    let (group, rest) = resource.split_once(':').unwrap();
    let (rest, name) = rest.split_once('=').unwrap_or((rest, ""));
    let (resource, subresource) = rest.split_once('/').unwrap_or((rest, ""));
    Ok(ResourceAttributes {
        namespace: "demo".into(),
        verb: verb.into(),
        group: group.into(),
        resource: resource.into(),
        name: name.into(),
        subresource: subresource.into(),
    })
}

/// A subresource stands after its resource and a slash, as in `pods/status`,
/// and `*/scale` is the scale of every resource (`types.go`,
/// `PolicyRule.Resources`).
#[test]
fn a_subresource_is_named_with_its_resource() {
    for (resources, asked, given) in [
        (&["pods"][..], ":pods", true),
        (&["pods"], ":pods/status", false),
        (&["pods/status"], ":pods/status", true),
        (&["pods/status"], ":pods", false),
        (&["pods/status"], ":pods/log", false),
        (&["pods/status"], ":nodes/status", false),
        (&["*/status"], ":pods/status", true),
        (&["*/status"], ":nodes/status", true),
        (&["*/status"], ":pods", false),
        (&["*/status"], ":pods/log", false),
        (&["*"], ":pods", true),
        (&["*"], ":pods/status", true),
        // A star is all of them or stands in front, and never behind.
        (&["pods/*"], ":pods/status", false),
        (&["pods/*"], ":pods", false),
        (&["po*"], ":pods", false),
        (&["services", "pods/log"], ":pods/log", true),
    ] {
        let rbac = alice_has(vec![rule("", resources, &["get"])], "");
        assert_eq!(
            asks(&rbac, "alice", wants("get", asked)),
            given,
            "{resources:?} for {asked}"
        );
    }
}

/// The evaluator can also be given the subresources by themselves. They are
/// those of the resources in the same rule.
#[test]
fn subresources_of_a_rule_belong_to_its_resources() {
    let of_pods = PolicyRule {
        subresources: strings(&["status"]),
        ..rule("", &["pods"], &["get"])
    };
    let rbac = alice_has(vec![of_pods], "");
    assert!(asks(&rbac, "alice", wants("get", ":pods/status")));
    assert!(!asks(&rbac, "alice", wants("get", ":pods/log")));
    assert!(!asks(&rbac, "alice", wants("get", ":secrets/status")));
}

/// With names a rule is for these objects. A request that names none, as one
/// that lists or creates, is not among them.
#[test]
fn names_leave_out_what_names_no_object() {
    let verbs = ["get", "list", "watch", "create", "deletecollection"];
    let one = named(rule("", &["configmaps"], &verbs), &["settings"]);
    let rbac = alice_has(vec![one], "");
    assert!(asks(&rbac, "alice", wants("get", ":configmaps=settings")));
    assert!(!asks(&rbac, "alice", wants("get", ":configmaps=other")));
    for verb in &verbs[1..] {
        assert!(!asks(&rbac, "alice", wants(verb, ":configmaps")), "{verb}");
    }
}

#[test]
fn a_group_is_compared_as_a_whole_and_a_star_is_all_of_them() {
    for (group, asked, given) in [
        ("apps", "apps:deployments", true),
        ("apps", ":deployments", false),
        ("", "apps:deployments", false),
        ("*", "apps:deployments", true),
        ("*", ":deployments", true),
    ] {
        let rbac = alice_has(vec![rule(group, &["deployments"], &["get"])], "");
        let answer = asks(&rbac, "alice", wants("get", asked));
        assert_eq!(answer, given, "{group:?} for {asked}");
    }
}

/// Paths are not in any namespace, so what is bound in one does not give them.
#[test]
fn a_path_takes_a_binding_for_the_whole_cluster() {
    for (namespace, given) in [("", true), ("demo", false)] {
        let rbac = alice_has(vec![paths(&["/metrics"], &["get"])], namespace);
        assert_eq!(asks(&rbac, "alice", Err("/metrics")), given);
    }
}

#[test]
fn a_star_at_the_end_of_a_path_is_everything_below_it() {
    for (url, asked, given) in [
        ("/api/*", "/api/v1", true),
        ("/api/*", "/api", false),
        ("/api/*", "/apis", false),
        ("/api*", "/apis", true),
        ("*", "/healthz", true),
        ("/api", "/api/v1", false),
        ("/a/*/c", "/a/b/c", false),
    ] {
        let rbac = alice_has(vec![paths(&[url], &["get"])], "");
        assert_eq!(asks(&rbac, "alice", Err(asked)), given, "{url} for {asked}");
    }
}

/// A rule about resources says nothing about paths, and the other way round.
#[test]
fn resources_and_paths_are_two_things() {
    let everything = rule("*", &["*"], &["*"]);
    assert!(!asks(
        &alice_has(vec![everything], ""),
        "alice",
        Err("/api")
    ));
    let every_path = paths(&["*"], &["*"]);
    let rbac = alice_has(vec![every_path], "");
    assert!(!asks(&rbac, "alice", wants("get", ":pods")));
}

/// The second one takes the place of the first: who is not in it any more has
/// lost what it gave.
#[test]
fn a_binding_that_is_written_again_replaces_the_one_before() {
    let rbac = alice_has(vec![rule("", &["pods"], &["get"])], "demo");
    assert!(asks(&rbac, "alice", wants("get", ":pods")));
    rbac.upsert_binding(binding("demo", vec![subject("User", "bob", "")]));
    assert!(asks(&rbac, "bob", wants("get", ":pods")));
    assert!(!asks(&rbac, "alice", wants("get", ":pods")));

    // One with the same name in another namespace is another one.
    rbac.upsert_binding(binding("other", vec![subject("User", "carol", "")]));
    assert!(asks(&rbac, "bob", wants("get", ":pods")));
}

/// A binding in a namespace may leave out the namespace of a service account:
/// it is its own (`validation/rule.go::appliesToUser`).
#[test]
fn a_service_account_without_a_namespace_is_one_of_the_binding() {
    let user = "system:serviceaccount:demo:robot";
    let rbac = alice_has(vec![rule("", &["pods"], &["get"])], "demo");
    rbac.upsert_binding(binding(
        "demo",
        vec![subject("ServiceAccount", "robot", "")],
    ));
    assert!(asks(&rbac, user, wants("get", ":pods")));

    let rbac = alice_has(vec![rule("", &["pods"], &["get"])], "");
    rbac.upsert_binding(binding("", vec![subject("ServiceAccount", "robot", "")]));
    assert!(!asks(&rbac, user, wants("get", ":pods")));
    assert!(!asks(
        &rbac,
        "system:serviceaccount::robot",
        wants("get", ":pods")
    ));
}

/// Somebody has all that is in a role if each verb on each resource in it is in
/// one of the rules they have (`validation/policy_comparator.go::Covers`).
#[test]
fn rules_cover_what_is_in_one_of_them() {
    let read_pods = || rule("", &["pods"], &["get", "list"]);
    let everything = || rule("*", &["*"], &["*"]);
    let covered: &[(Vec<PolicyRule>, Vec<PolicyRule>)] = &[
        (vec![], vec![]),
        (vec![everything()], vec![read_pods()]),
        (vec![everything()], vec![everything()]),
        (vec![read_pods()], vec![rule("", &["pods"], &["get"])]),
        // Each of the two has a part of it.
        (
            vec![
                rule("", &["pods"], &["get"]),
                rule("", &["pods"], &["list"]),
            ],
            vec![read_pods()],
        ),
        (
            vec![read_pods()],
            vec![named(rule("", &["pods"], &["get"]), &["web"])],
        ),
        (
            vec![named(read_pods(), &["web", "db"])],
            vec![named(read_pods(), &["db"])],
        ),
        (
            vec![rule("", &["*/status"], &["get"])],
            vec![rule("", &["pods/status"], &["get"])],
        ),
        (
            vec![paths(&["/api/*"], &["get"])],
            vec![paths(&["/api/v1"], &["get"])],
        ),
        (
            vec![paths(&["*"], &["*"])],
            vec![paths(&["/api/*"], &["get"])],
        ),
    ];
    for (held, wanted) in covered {
        let missing = not_covered(held, wanted);
        assert!(
            missing.is_empty(),
            "{held:?} for {wanted:?} lacks {missing:?}"
        );
    }

    let lacking: &[(Vec<PolicyRule>, Vec<PolicyRule>)] = &[
        (vec![], vec![read_pods()]),
        (vec![read_pods()], vec![everything()]),
        (vec![read_pods()], vec![rule("", &["pods"], &["*"])]),
        (vec![read_pods()], vec![rule("", &["pods"], &["delete"])]),
        (vec![read_pods()], vec![rule("", &["secrets"], &["get"])]),
        (vec![read_pods()], vec![rule("apps", &["pods"], &["get"])]),
        (vec![read_pods()], vec![rule("", &["pods/log"], &["get"])]),
        // One object is less than all of them.
        (vec![named(read_pods(), &["web"])], vec![read_pods()]),
        (
            vec![named(read_pods(), &["web"])],
            vec![named(read_pods(), &["web", "db"])],
        ),
        (vec![everything()], vec![paths(&["/api"], &["get"])]),
        (vec![paths(&["*"], &["*"])], vec![read_pods()]),
        (
            vec![paths(&["/api/*"], &["get"])],
            vec![paths(&["/api*"], &["get"])],
        ),
        (
            vec![paths(&["/api/*"], &["get"])],
            vec![paths(&["*"], &["get"])],
        ),
    ];
    for (held, wanted) in lacking {
        assert!(
            !not_covered(held, wanted).is_empty(),
            "{held:?} for {wanted:?}"
        );
    }
}

/// What is missing is named piece by piece, for the message about it.
#[test]
fn what_is_not_covered_is_named_in_its_smallest_pieces() {
    let held = [rule("", &["pods"], &["get"])];
    let wanted = [rule("", &["pods", "secrets"], &["get", "delete"])];
    let missing: Vec<String> = not_covered(&held, &wanted)
        .iter()
        .map(|rule| format!("{} {}", rule.verbs.join(","), rule.resources.join(",")))
        .collect();
    assert_eq!(missing, ["delete pods", "get secrets", "delete secrets"]);
}
