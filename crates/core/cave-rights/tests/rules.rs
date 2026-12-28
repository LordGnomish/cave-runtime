// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What `rules` promises, for all rules of a small world, and for many drawn ones.

use cave_rights::rules::{
    Request, Rule, Subject, not_covered, path_rule_allows, rule_allows, subject_matches,
};

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| value.to_string()).collect()
}

/// Every choice of some of `all`, none and all of them included.
fn choices(all: &[&str]) -> Vec<Vec<String>> {
    (0..1 << all.len())
        .map(|bits: usize| {
            let chosen = (0..all.len()).filter(|i| bits >> i & 1 == 1);
            chosen.map(|i| all[i].to_string()).collect()
        })
        .collect()
}

/// xorshift64: the same numbers in every run.
struct Dice(u64);

impl Dice {
    fn below(&mut self, end: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % end as u64) as usize
    }

    /// None, one or two of `all`.
    fn some(&mut self, all: &[&str]) -> Vec<String> {
        let count = self.below(3);
        (0..count)
            .map(|_| all[self.below(all.len())].to_string())
            .collect()
    }

    fn rules(&mut self) -> Vec<Rule> {
        let count = self.below(4);
        let one = |dice: &mut Self| Rule {
            api_groups: dice.some(&GROUPS),
            resources: dice.some(&RESOURCES),
            verbs: dice.some(&VERBS),
            resource_names: dice.some(&["a", "b"]),
            subresources: vec![],
            non_resource_urls: dice.some(&["*", "**", "/a", "/a*", "/a**", "/a/*", "/a/b"]),
        };
        (0..count).map(|_| one(self)).collect()
    }
}

const VERBS: [&str; 3] = ["get", "list", "*"];
const GROUPS: [&str; 3] = ["", "apps", "*"];
const RESOURCES: [&str; 5] = ["pods", "nodes", "pods/status", "*/status", "*"];
const PATHS: [&str; 7] = ["/", "/a", "/ab", "/a/", "/a/b", "/a/bc", "/a/*"];

fn requests() -> Vec<Request<'static>> {
    let mut all = Vec::new();
    for verb in ["get", "list", "watch"] {
        for group in ["", "apps", "batch"] {
            for resource in ["pods", "nodes"] {
                for subresource in ["", "status"] {
                    for name in ["", "a", "c"] {
                        all.push(Request {
                            verb,
                            group,
                            resource,
                            subresource,
                            name,
                        });
                    }
                }
            }
        }
    }
    all
}

#[test]
fn a_rule_has_the_verb_the_group_the_resource_and_the_name() {
    let (verbs, groups) = (choices(&VERBS), choices(&GROUPS));
    let (resources, names) = (choices(&RESOURCES), choices(&["a", "b"]));
    let requests = requests();
    let one_of =
        |list: &[String], good: &[&str]| good.iter().any(|x| list.contains(&x.to_string()));
    let mut given = 0;
    for verbs in &verbs {
        for api_groups in &groups {
            for resources in &resources {
                for resource_names in &names {
                    let rule = [Rule {
                        verbs: verbs.clone(),
                        api_groups: api_groups.clone(),
                        resources: resources.clone(),
                        resource_names: resource_names.clone(),
                        ..Default::default()
                    }];
                    for request in &requests {
                        let whole = format!("{}/{}", request.resource, request.subresource);
                        let good = match request.subresource {
                            "" => [request.resource, "*", "*"],
                            _ => [whole.as_str(), "*/status", "*"],
                        };
                        let expected = one_of(verbs, &[request.verb, "*"])
                            && one_of(api_groups, &[request.group, "*"])
                            && one_of(resources, &good)
                            && (resource_names.is_empty()
                                || one_of(resource_names, &[request.name]));
                        assert_eq!(
                            rule_allows(&rule, request),
                            expected,
                            "{rule:?} {request:?}"
                        );
                        assert!(!path_rule_allows(&rule, request.verb, "/a"));
                        given += usize::from(expected);
                    }
                }
            }
        }
    }
    assert!(given > 1000);
}

#[test]
fn subresources_by_themselves_belong_to_the_resources_of_their_rule() {
    for resources in choices(&["pods", "nodes"]) {
        for subresources in choices(&["status", "log", "*"]) {
            let rule = [Rule {
                verbs: strings(&["get"]),
                api_groups: strings(&[""]),
                resources: resources.clone(),
                subresources: subresources.clone(),
                ..Default::default()
            }];
            for resource in ["pods", "nodes", "secrets"] {
                for subresource in ["", "status", "log", "exec"] {
                    let request = Request {
                        verb: "get",
                        group: "",
                        resource,
                        subresource,
                        name: "",
                    };
                    let has = |list: &[String], one: &str| list.contains(&one.to_string());
                    let expected = has(&resources, resource)
                        && (subresource.is_empty()
                            || has(&subresources, "*")
                            || has(&subresources, subresource));
                    assert_eq!(
                        rule_allows(&rule, &request),
                        expected,
                        "{rule:?} {request:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn a_path_is_given_by_itself_or_by_its_beginning_with_stars() {
    // What each gives, of `PATHS`.
    let gives: [(&str, &[&str]); 8] = [
        ("*", &PATHS),
        ("**", &PATHS),
        ("/a", &["/a"]),
        ("/a*", &["/a", "/ab", "/a/", "/a/b", "/a/bc", "/a/*"]),
        ("/a/*", &["/a/", "/a/b", "/a/bc", "/a/*"]),
        ("/a/**", &["/a/", "/a/b", "/a/bc", "/a/*"]),
        ("/a/b*", &["/a/b", "/a/bc"]),
        ("/*/b", &[]),
    ];
    let urls = gives.map(|(url, _)| url);
    for non_resource_urls in choices(&urls) {
        for verbs in choices(&VERBS) {
            let rule = [Rule {
                verbs: verbs.clone(),
                non_resource_urls: non_resource_urls.clone(),
                ..Default::default()
            }];
            for verb in ["get", "list", "watch"] {
                for path in PATHS {
                    let expected = verbs.iter().any(|one| one == verb || one == "*")
                        && gives.iter().any(|(url, paths)| {
                            non_resource_urls.contains(&url.to_string()) && paths.contains(&path)
                        });
                    let given = path_rule_allows(&rule, verb, path);
                    assert_eq!(given, expected, "{rule:?} {verb} {path}");
                }
            }
        }
    }
}

#[test]
fn one_rule_is_enough_and_two_do_not_help_each_other() {
    let mut dice = Dice(1);
    let requests = requests();
    for _ in 0..5000 {
        let rules = dice.rules();
        for request in &requests {
            let one = rules.chunks(1).any(|rule| rule_allows(rule, request));
            assert_eq!(rule_allows(&rules, request), one, "{rules:?} {request:?}");
        }
        for path in PATHS {
            let one = rules
                .chunks(1)
                .any(|rule| path_rule_allows(rule, "get", path));
            assert_eq!(
                path_rule_allows(&rules, "get", path),
                one,
                "{rules:?} {path}"
            );
        }
    }
}

/// Whether `more` allows whatever `less` allows.
fn is_within(less: &[Rule], more: &[Rule], requests: &[Request]) -> bool {
    let of_objects = |one: &Request| !rule_allows(less, one) || rule_allows(more, one);
    let of_paths = |path: &&str| {
        ["get", "list", "watch"]
            .iter()
            .all(|verb| !path_rule_allows(less, verb, path) || path_rule_allows(more, verb, path))
    };
    requests.iter().all(of_objects) && PATHS.iter().all(of_paths)
}

#[test]
fn if_nothing_is_missing_everything_was_there() {
    let mut dice = Dice(2);
    let requests = requests();
    let (mut nothing, mut something) = (0, 0);
    for _ in 0..20_000 {
        let (held, wanted) = (dice.rules(), dice.rules());
        let missing = not_covered(&held, &wanted);
        if missing.is_empty() {
            nothing += 1;
            assert!(is_within(&wanted, &held, &requests), "{held:?} {wanted:?}");
        } else {
            something += 1;
            assert!(missing.len() <= 6);
            // It is a part of what is wanted, and with it nothing is missing
            // that was named.
            assert!(
                is_within(&missing, &wanted, &requests),
                "{missing:?} {wanted:?}"
            );
            let held = [held, missing.clone()].concat();
            assert!(not_covered(&held, &missing).is_empty());
        }
        assert!(not_covered(&wanted, &wanted).is_empty(), "{wanted:?}");
    }
    assert!(nothing > 1000 && something > 1000, "{nothing} {something}");
}

#[test]
fn of_more_than_ten_thousand_pieces_something_is_missing() {
    let numbers = |count: usize| (0..count).map(|i| i.to_string()).collect::<Vec<_>>();
    // Each of the two gives one half.
    let held: Vec<Rule> = [0, 1]
        .map(|half| Rule {
            verbs: strings(&["get"]),
            api_groups: strings(&[""]),
            resources: strings(&["*"]),
            resource_names: numbers(20_000).into_iter().skip(half).step_by(2).collect(),
            ..Default::default()
        })
        .into();
    let wanted = |names: usize| {
        [Rule {
            verbs: strings(&["get"]),
            api_groups: strings(&[""]),
            resources: strings(&["pods"]),
            resource_names: numbers(names),
            ..Default::default()
        }]
    };
    assert!(not_covered(&held, &wanted(10_000)).is_empty());
    assert_eq!(not_covered(&held, &wanted(10_001)).len(), 1);
    // The limit is for all rules together.
    let two = [wanted(5000), wanted(5001)].concat();
    assert_eq!(not_covered(&held, &two).len(), 1);
    // One rule that gives all of it is found all the same.
    let all = [Rule {
        resource_names: vec![],
        ..held[0].clone()
    }];
    assert!(not_covered(&all, &wanted(10_001)).is_empty());
}

#[test]
fn a_subject_is_a_user_a_group_or_a_service_account() {
    let names = ["a", "b", "", "system:serviceaccount:n:a"];
    let users = [
        "a",
        "",
        "system:serviceaccount:n:a",
        "system:serviceaccount:m:a",
        "system:serviceaccount::a",
        "system:serviceaccount:n:",
    ];
    let mut found = 0;
    for kind in ["User", "Group", "ServiceAccount", "user", ""] {
        for name in names {
            for own in ["", "n", "m"] {
                for of_binding in ["", "n", "m"] {
                    for user in users {
                        for groups in choices(&["a", "b"]) {
                            let subject = Subject {
                                kind: kind.into(),
                                name: name.into(),
                                namespace: own.into(),
                            };
                            let place = if own.is_empty() { of_binding } else { own };
                            let account = format!("system:serviceaccount:{place}:{name}");
                            let expected = match kind {
                                "User" => user == name,
                                "Group" => groups.contains(&name.to_string()),
                                "ServiceAccount" => !place.is_empty() && user == account,
                                _ => false,
                            };
                            let other = Subject {
                                kind: "User".into(),
                                name: "somebody else".into(),
                                namespace: String::new(),
                            };
                            let given = subject_matches(
                                &[other, subject.clone()],
                                of_binding,
                                user,
                                &groups,
                            );
                            assert_eq!(given, expected, "{subject:?} {of_binding} {user}");
                            found += usize::from(expected);
                        }
                    }
                }
            }
        }
    }
    assert!(found > 100);
    assert!(!subject_matches(&[], "n", "a", &strings(&["a"])));
}

/// Whoever wants subresources by themselves has to hold `*`: nothing less is
/// enough, and nothing more is asked for.
#[test]
fn subresources_by_themselves_take_every_resource() {
    let rule = |resources: &[String], subresources: &[String]| Rule {
        verbs: strings(&["get"]),
        api_groups: strings(&[""]),
        resources: resources.to_vec(),
        subresources: subresources.to_vec(),
        ..Default::default()
    };
    let requests = requests();
    let of = choices(&RESOURCES);
    for has in &of {
        for its in choices(&["status", "*"]) {
            let held = [rule(has, &its)];
            for resources in &of {
                for subresources in choices(&["status", "*"]).into_iter().skip(1) {
                    let wanted = [rule(resources, &subresources)];
                    let missing = not_covered(&held, &wanted);
                    let every = has.contains(&"*".to_string());
                    assert_eq!(missing.is_empty(), every, "{held:?} {wanted:?}");
                    assert!(!every || is_within(&wanted, &held, &requests));
                }
            }
        }
    }
}
