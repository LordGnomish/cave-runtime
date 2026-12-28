// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! Whoever may hand rules on gives nothing away that they do not have: if
//! nothing of `wanted` is missing in `held`, then `held` allows every request
//! that `wanted` allows. Shown for many rules that are drawn.

use cave_apiserver::rbac::{
    not_covered, Binding, NonResourceAttributes, PolicyRule, RbacAuthorizer, ResourceAttributes,
    Role, Subject, SubjectAccessReview, SubjectAccessReviewSpec,
};

/// xorshift64: the same numbers in every run.
struct Dice(u64);

impl Dice {
    fn below(&mut self, end: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % end as u64) as usize
    }

    /// At least `least` and at most two of `all`.
    fn some(&mut self, least: usize, all: &[&str]) -> Vec<String> {
        let count = least + self.below(3 - least);
        (0..count)
            .map(|_| all[self.below(all.len())].to_string())
            .collect()
    }
}

const VERBS: [&str; 3] = ["get", "list", "*"];
const GROUPS: [&str; 3] = ["", "apps", "*"];
const RESOURCES: [&str; 7] = [
    "pods",
    "nodes",
    "pods/status",
    "pods/log",
    "*/status",
    "*/log",
    "*",
];
const SUBRESOURCES: [&str; 3] = ["status", "log", "*"];
const NAMES: [&str; 3] = ["", "a", "b"];
const PATHS: [&str; 12] = [
    "*", "**", "/*", "/a", "/a*", "/a**", "/a/", "/a/*", "/a/**", "/a/*/b", "/a/b", "/a/b*",
];
const ASKED_PATHS: [&str; 9] = [
    "/", "/a", "/ab", "/a/", "/a/*", "/a/**", "/a/b", "/a/*/b", "/a/bc",
];

fn rules(dice: &mut Dice) -> Vec<PolicyRule> {
    let one = |dice: &mut Dice| {
        let paths = dice.below(2) == 0;
        let verbs = dice.some(1, &VERBS);
        if paths {
            return PolicyRule {
                verbs,
                non_resource_urls: dice.some(1, &PATHS),
                ..Default::default()
            };
        }
        let subresources = match dice.below(6) {
            0 => dice.some(1, &SUBRESOURCES),
            _ => vec![],
        };
        let resource_names = match dice.below(2) {
            0 => dice.some(1, &NAMES),
            _ => vec![],
        };
        PolicyRule {
            verbs,
            api_groups: dice.some(1, &GROUPS),
            resources: dice.some(1, &RESOURCES),
            subresources,
            resource_names,
            ..Default::default()
        }
    };
    (0..1 + dice.below(3)).map(|_| one(dice)).collect()
}

/// `rules` for `alice` in the whole cluster.
fn with(rules: &[PolicyRule]) -> RbacAuthorizer {
    let rbac = RbacAuthorizer::new();
    rbac.upsert_role(Role {
        tenant_id: String::new(),
        namespace: String::new(),
        name: "role".into(),
        rules: rules.to_vec(),
    });
    rbac.upsert_binding(Binding {
        tenant_id: String::new(),
        namespace: String::new(),
        name: "binding".into(),
        subjects: vec![Subject {
            kind: "User".into(),
            name: "alice".into(),
            namespace: String::new(),
        }],
        role_kind: "ClusterRole".into(),
        role_name: "role".into(),
    });
    rbac
}

/// Every request with these names, as `alice` sends it.
fn requests() -> Vec<SubjectAccessReviewSpec> {
    let spec = |resource_attributes, non_resource_attributes| SubjectAccessReviewSpec {
        user: "alice".into(),
        groups: vec![],
        tenant_id: String::new(),
        resource_attributes,
        non_resource_attributes,
    };
    let mut all = Vec::new();
    for verb in ["get", "list", "watch"] {
        for path in ASKED_PATHS {
            let (path, verb) = (path.into(), verb.into());
            all.push(spec(None, Some(NonResourceAttributes { path, verb })));
        }
        for group in ["", "apps", "batch"] {
            for resource in ["pods", "nodes", "secrets"] {
                for subresource in ["", "status", "log", "exec"] {
                    for name in ["", "a", "b", "c"] {
                        let what = ResourceAttributes {
                            namespace: String::new(),
                            verb: verb.into(),
                            group: group.into(),
                            resource: resource.into(),
                            name: name.into(),
                            subresource: subresource.into(),
                        };
                        all.push(spec(Some(what), None));
                    }
                }
            }
        }
    }
    all
}

#[test]
fn what_is_handed_on_was_there_before() {
    let requests = requests();
    let mut dice = Dice(20_261_228);
    let mut covered = 0;
    for _ in 0..20_000 {
        let (held, wanted) = (rules(&mut dice), rules(&mut dice));
        if !not_covered(&held, &wanted).is_empty() {
            continue;
        }
        covered += 1;
        let (has, gets) = (with(&held), with(&wanted));
        for spec in &requests {
            let allows = |rbac: &RbacAuthorizer| {
                let review = SubjectAccessReview {
                    spec: spec.clone(),
                    status: Default::default(),
                };
                rbac.review(review).status.allowed
            };
            assert!(
                !allows(&gets) || allows(&has),
                "{spec:?}\nis allowed by {wanted:?}\nand not by {held:?}"
            );
        }
    }
    assert!(covered > 1000, "{covered} pairs say something");
}
