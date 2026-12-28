// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What the rules of roles and cluster roles give, as in Kubernetes.
//!
//! Upstream: kubernetes/kubernetes v1.36.0
//!   * `pkg/apis/rbac/v1/evaluation_helpers.go` (what a rule matches).
//!   * `pkg/registry/rbac/validation/rule.go` (whom a binding names) and
//!     `policy_comparator.go` (`Covers`).

/// One rule of a role: what it gives is the verbs on the resources of the
/// groups, and the verbs on the paths.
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

/// Whom a binding names.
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

/// True if and only if one of `subjects` names somebody: a user with the name
/// `user`, one of `groups`, or a service account that `user` is the name of. A
/// service account without a namespace is one in `namespace`, and none if that
/// is empty, too (`validation/rule.go::appliesToUser`).
pub fn subject_matches(
    subjects: &[Subject],
    namespace: &str,
    user: &str,
    groups: &[String],
) -> bool {
    for subject in subjects {
        let is_it = match subject.kind.as_str() {
            "User" => subject.name == user,
            "Group" => has(groups, &subject.name),
            "ServiceAccount" => {
                // Without a namespace it is one of the namespace of the binding.
                let namespace = match subject.namespace.as_str() {
                    "" => namespace,
                    own => own,
                };
                let account = user.strip_prefix("system:serviceaccount:");
                !namespace.is_empty()
                    && account
                        .is_some_and(|account| is_pair(account, namespace, ':', &subject.name))
            }
            _ => false,
        };
        if is_it {
            return true;
        }
    }
    false
}

/// True if and only if one rule has the verb, the group and the resource of the
/// request, each of them or `*`, and its name or no names.
///
/// So a rule without a verb, a group or a resource gives nothing. `pods/status`
/// is a resource of its own: `pods` does not give it, and `*/status` does. A
/// rule with names does not give a request without one.
pub fn rule_allows(rules: &[Rule], request: &Request) -> bool {
    for rule in rules {
        if has_or_star(&rule.verbs, request.verb)
            && has_or_star(&rule.api_groups, request.group)
            && resource_matches(rule, request)
            // A request that names no object is not about one of these.
            && (rule.resource_names.is_empty() || has(&rule.resource_names, request.name))
        {
            return true;
        }
    }
    false
}

/// Resources match: `pods` matches `pods` and none of its subresources; for a
/// request of a subresource, `pods/status`, `*/status` or `*` has to be there
/// (`evaluation_helpers.go::ResourceMatches`).
fn resource_matches(rule: &Rule, request: &Request) -> bool {
    let (resource, subresource) = (request.resource, request.subresource);
    if subresource.is_empty() {
        return has_or_star(&rule.resources, resource);
    }
    let by_itself = has_or_star(&rule.subresources, subresource);
    for one in &rule.resources {
        if one == "*"
            || is_pair(one, resource, '/', subresource)
            || is_pair(one, "*", '/', subresource)
            || by_itself && one == resource
        {
            return true;
        }
    }
    false
}

/// True if and only if one rule has the verb or `*`, and the path or the
/// beginning of it with stars behind.
///
/// So a rule without a verb or a path gives no path.
pub fn path_rule_allows(rules: &[Rule], verb: &str, path: &str) -> bool {
    for rule in rules {
        if has_or_star(&rule.verbs, verb) && one_covers(&rule.non_resource_urls, path) {
            return true;
        }
    }
    false
}

fn one_covers(urls: &[String], path: &str) -> bool {
    for url in urls {
        if path_covers(url, path) {
            return true;
        }
    }
    false
}

/// Whether a path in a rule gives `path`, which can also be the path of another
/// rule. Stars at the end stand for whatever comes there, one as well as two
/// (`evaluation_helpers.go::NonResourceURLMatches`,
/// `policy_comparator.go::nonResourceURLCovers`).
fn path_covers(url: &str, path: &str) -> bool {
    url == path || url.ends_with('*') && path.starts_with(url.trim_end_matches('*'))
}

fn has(list: &[String], value: &str) -> bool {
    for one in list {
        if one == value {
            return true;
        }
    }
    false
}

fn has_or_star(list: &[String], value: &str) -> bool {
    has(list, "*") || has(list, value)
}

/// Whether `text` is `first`, `between` and `second`, one after the other.
fn is_pair(text: &str, first: &str, between: char, second: &str) -> bool {
    match text.strip_prefix(first) {
        Some(rest) => rest.strip_prefix(between) == Some(second),
        None => false,
    }
}

// ── What gives more than somebody has ─────────────────────────────────────────

/// More than this is not said about what is missing.
const MOST_MISSING: usize = 6;

/// The pieces that rules are taken apart to at most. Rules that name more give
/// more than somebody has, unless one rule of theirs covers each.
const MOST_PIECES: usize = 10_000;

/// Some of what `wanted` gives and none of the rules in `held` does, in pieces
/// of one verb on one resource or path (`policy_comparator.go::Covers`).
///
/// If it is empty, `held` allows every request that `wanted` allows. It is not
/// the other way round: a piece is looked for in one rule of `held` at a time,
/// and of rules with more than 10,000 pieces something is always missing, unless
/// one rule of `held` gives each whole. At most six pieces are named.
pub fn not_covered(held: &[Rule], wanted: &[Rule]) -> Vec<Rule> {
    let mut missing: Vec<Rule> = Vec::new();
    let mut left = MOST_PIECES;
    for rule in wanted {
        // Without names of subresources by themselves it is as good as its
        // pieces.
        if rule.subresources.is_empty() && one_rule_covers(held, rule) {
            continue;
        }
        let count = number_of_pieces(rule);
        if count > left {
            missing.push(piece(rule, 0));
            return missing;
        }
        left -= count;
        let mut n = 0;
        while n < count {
            let piece = piece(rule, n);
            if !one_rule_covers(held, &piece) && !missing.contains(&piece) {
                missing.push(piece);
            }
            if missing.len() == MOST_MISSING {
                return missing;
            }
            n += 1;
        }
    }
    missing
}

fn one_rule_covers(held: &[Rule], wanted: &Rule) -> bool {
    for rule in held {
        if covers(rule, wanted) {
            return true;
        }
    }
    false
}

fn number_of_pieces(rule: &Rule) -> usize {
    pieces_of_resources(rule)
        .saturating_add((rule.non_resource_urls.len()).saturating_mul(rule.verbs.len()))
}

fn pieces_of_resources(rule: &Rule) -> usize {
    // Subresources that are given by themselves can be any of them. To hold
    // every resource is enough for that, and nothing less is.
    let resources = rule.resources.len() + usize::from(!rule.subresources.is_empty());
    (rule.api_groups.len())
        .saturating_mul(resources)
        .saturating_mul(rule.verbs.len())
        .saturating_mul(rule.resource_names.len().max(1))
}

/// Piece `n` of the [`number_of_pieces`] of a rule. Each has at most one group,
/// resource, verb and name, or one path and one verb
/// (`policy_comparator.go::BreakdownRule`). The last of these changes first.
fn piece(rule: &Rule, n: usize) -> Rule {
    let verbs = rule.verbs.len();
    let of_resources = pieces_of_resources(rule);
    if n >= of_resources {
        let n = n - of_resources;
        return Rule {
            non_resource_urls: vec![rule.non_resource_urls[n / verbs].clone()],
            verbs: vec![rule.verbs[n % verbs].clone()],
            ..Default::default()
        };
    }
    let names = rule.resource_names.len().max(1);
    let (n, name) = (n / names, n % names);
    let (n, verb) = (n / verbs, n % verbs);
    let resources = rule.resources.len() + usize::from(!rule.subresources.is_empty());
    let (group, resource) = (n / resources, n % resources);
    Rule {
        api_groups: vec![rule.api_groups[group].clone()],
        resources: vec![match rule.resources.get(resource) {
            Some(resource) => resource.clone(),
            None => "*".into(),
        }],
        verbs: vec![rule.verbs[verb].clone()],
        resource_names: match rule.resource_names.get(name) {
            Some(name) => vec![name.clone()],
            None => vec![],
        },
        ..Default::default()
    }
}

/// Whether every one of `wanted` is in `held`.
fn contains_all(held: &[String], wanted: &[String]) -> bool {
    if let [one] = wanted {
        return has(held, one);
    }
    // Both can be long, so `held` is not looked through for each.
    let mut held: Vec<&str> = held.iter().map(String::as_str).collect();
    held.sort_unstable();
    for one in wanted {
        if held.binary_search(&one.as_str()).is_err() {
            return false;
        }
    }
    true
}

/// Whether `rule` gives all of `piece` (`policy_comparator.go::ruleCovers`).
fn covers(rule: &Rule, piece: &Rule) -> bool {
    let all = |held: &[String], wanted: &[String]| has(held, "*") || contains_all(held, wanted);
    if !all(&rule.verbs, &piece.verbs) || !all(&rule.api_groups, &piece.api_groups) {
        return false;
    }
    for resource in &piece.resources {
        if !resource_covered(&rule.resources, resource) {
            return false;
        }
    }
    for path in &piece.non_resource_urls {
        if !one_covers(&rule.non_resource_urls, path) {
            return false;
        }
    }
    rule.resource_names.is_empty()
        || !piece.resource_names.is_empty()
            && contains_all(&rule.resource_names, &piece.resource_names)
}

/// Whether a resource of another rule, `pods` or `pods/status`, is in `held`.
fn resource_covered(held: &[String], wanted: &str) -> bool {
    let subresource = wanted.split_once('/').map(|(_, subresource)| subresource);
    for one in held {
        if one == "*" || one == wanted {
            return true;
        }
        if subresource.is_some_and(|subresource| is_pair(one, "*", '/', subresource)) {
            return true;
        }
    }
    false
}
