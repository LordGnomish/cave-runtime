// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! What `routes` promises, for every table and path of a small world.

use cave_rights::routes::{Group, One, decided, is_below, who_may_use};

/// Every path of up to three parts, with an empty part at the end, too.
fn paths() -> Vec<String> {
    let mut all = vec![String::new()];
    for parts in 0..3 {
        let longest: Vec<String> = all
            .iter()
            .filter(|path| path.matches('/').count() == parts)
            .cloned()
            .collect();
        for path in longest {
            all.extend(["", "a", "ab", "{b}"].map(|part| format!("{path}/{part}")));
        }
    }
    all
}

fn parts(path: &str) -> Vec<&str> {
    path.split('/').collect()
}

#[test]
fn below_a_path_is_what_begins_with_all_of_its_parts() {
    let paths = paths();
    for path in &paths {
        for group in &paths {
            let expected = parts(path).starts_with(&parts(group));
            assert_eq!(is_below(path, group), expected, "{path} below {group}");
        }
    }
}

const ONES: [One<u32>; 5] = [
    ("GET", "/a/*", 1),
    ("GET", "/a/ab", 2),
    ("POST", "/*/{b}", 3),
    ("GET", "/*", 4),
    ("DELETE", "/a/{b}/a", 5),
];

/// Some are below others, and none is there twice.
const GROUPS: [Group<u32>; 6] = [
    ("/a/ab", 10, 20),
    ("/a", 11, 21),
    ("", 12, 22),
    ("/a/ab/{b}", 13, 23),
    ("/ab", 14, 24),
    ("/a/a", 15, 25),
];

#[test]
fn a_line_for_the_route_and_then_the_longest_group() {
    let paths = paths();
    let (mut by_line, mut by_group, mut by_none) = (0, 0, 0);
    for bits in 0..1_usize << (ONES.len() + GROUPS.len()) {
        let chosen = |i: &usize| bits >> i & 1 == 1;
        let ones: Vec<_> = (0..5).filter(chosen).map(|i| ONES[i]).collect();
        let mut groups: Vec<_> = (0..6)
            .filter(|i| chosen(&(i + 5)))
            .map(|i| GROUPS[i])
            .collect();
        // The order of the groups plays no part.
        if bits % 2 == 1 {
            groups.reverse();
        }
        for method in ["GET", "HEAD", "POST", "DELETE", "get"] {
            for path in &paths {
                let reads = method == "GET" || method == "HEAD";
                let line = ones.iter().find(|(of, pattern, _)| {
                    let same = |(one, other): (&&str, &&str)| *one == "*" || one == other;
                    let (pattern, path) = (parts(pattern), parts(path));
                    (*of == method || reads && *of == "GET")
                        && pattern.len() == path.len()
                        && pattern.iter().zip(&path).all(same)
                });
                // The longest one is the beginning with the most parts.
                let group = (0..=parts(path).len()).rev().find_map(|count| {
                    let beginning = parts(path)[..count].join("/");
                    groups
                        .iter()
                        .find(|(group, ..)| count > 0 && *group == beginning)
                });
                let expected = match (line, group) {
                    (Some((.., given)), _) => Some(*given),
                    (None, Some((_, read, write))) => Some(if reads { *read } else { *write }),
                    (None, None) => None,
                };
                let given = decided(method, path, &ones, &groups);
                assert_eq!(given, expected, "{method} {path} {ones:?} {groups:?}");
                let given = who_may_use(method, path, &ones, &groups, 99);
                assert_eq!(given, expected.unwrap_or(99));
                by_line += usize::from(line.is_some());
                by_group += usize::from(line.is_none() && group.is_some());
                by_none += usize::from(expected.is_none());
            }
        }
    }
    assert!(by_line > 1000 && by_group > 1000 && by_none > 1000);
}

/// The table of the front door has no path twice. If it had, the last line counts.
#[test]
fn of_two_groups_with_the_same_path_the_last_one_counts() {
    let twice: [Group<u32>; 3] = [("/a", 1, 2), ("/a", 3, 4), ("", 5, 6)];
    assert_eq!(decided("GET", "/a/b", &[], &twice), Some(3));
    assert_eq!(decided("POST", "/a", &[], &twice), Some(4));
}
