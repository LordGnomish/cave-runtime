// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What the rules of roles and cluster roles give, as in Kubernetes.
//!
//! Upstream: kubernetes/kubernetes v1.36.0
//!   * `pkg/apis/rbac/v1/evaluation_helpers.go` (what a rule matches).
//!   * `pkg/registry/rbac/validation/rule.go` (whom a binding names) and
//!     `policy_comparator.go` (`Covers`).

use std::collections::HashSet;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Rule {
    pub api_groups: Vec<String>,
    /// `pods`, or with a subresource `pods/status`. `*` is all of them, and
    /// `*/status` the status of every resource.
    pub resources: Vec<String>,
    pub verbs: Vec<String>,
    pub resource_names: Vec<String>,
    /// Subresources of the `resources` in this rule, by themselves: `status`.
    /// `*` is all of them. A stored rule has none of these: there a
    /// subresource stands in `resources`, behind a slash.
    pub subresources: Vec<String>,
    /// Non-resource URL paths this rule grants access to. Mirrors
    /// `rbac/v1.PolicyRule.NonResourceURLs`.
    pub non_resource_urls: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct Subject {
    pub kind: String, // "User" | "Group" | "ServiceAccount"
    pub name: String,
    pub namespace: String,
}

/// A request about an object, or about all of a kind.
#[derive(Debug, Clone, Copy)]
pub struct Request<'a> {
    pub verb: &'a str,
    pub group: &'a str,
    pub resource: &'a str,
    /// `status` or `exec` for example, and empty for the object itself.
    pub subresource: &'a str,
    /// Empty if it names no object.
    pub name: &'a str,
}

/// `validation/rule.go::appliesToUser`.
pub fn subject_matches(
    subjects: &[Subject],
    namespace: &str,
    user: &str,
    groups: &[String],
) -> bool {
    subjects.iter().any(|s| match s.kind.as_str() {
        "User" => s.name == user,
        "Group" => groups.iter().any(|g| g == &s.name),
        "ServiceAccount" => {
            // Without a namespace it is one of the namespace of the binding.
            let namespace = match s.namespace.as_str() {
                "" => namespace,
                own => own,
            };
            !namespace.is_empty() && user == format!("system:serviceaccount:{namespace}:{}", s.name)
        }
        _ => false,
    })
}

pub fn rule_allows(rules: &[Rule], request: &Request) -> bool {
    let one_of = |list: &[String], value: &str| list.iter().any(|x| x == "*" || x == value);
    rules.iter().any(|r| {
        one_of(&r.verbs, request.verb)
            && one_of(&r.api_groups, request.group)
            && resource_matches(r, request)
            // A request that names no object is not about one of these.
            && (r.resource_names.is_empty() || r.resource_names.iter().any(|name| name == request.name))
    })
}

/// Resources match: `pods` matches `pods` and none of its subresources; for a
/// request of a subresource, `pods/status`, `*/status` or `*` has to be there
/// (`evaluation_helpers.go::ResourceMatches`).
fn resource_matches(rule: &Rule, request: &Request) -> bool {
    let has = |list: &[String], value: &str| list.iter().any(|x| x == value);
    let (resource, subresource) = (request.resource, request.subresource);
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

pub fn path_rule_allows(rules: &[Rule], verb: &str, path: &str) -> bool {
    rules.iter().any(|r| {
        r.verbs.iter().any(|v| v == "*" || v == verb)
            && r.non_resource_urls.iter().any(|url| path_covers(url, path))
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
pub fn not_covered(held: &[Rule], wanted: &[Rule]) -> Vec<Rule> {
    let mut missing: Vec<Rule> = Vec::new();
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

fn number_of_pieces(rule: &Rule) -> usize {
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
fn pieces(rule: &Rule) -> impl Iterator<Item = Rule> + '_ {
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
                names().map(move |names| Rule {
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
        rule.verbs.iter().map(move |verb| Rule {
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
fn covers(rule: &Rule, piece: &Rule) -> bool {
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
